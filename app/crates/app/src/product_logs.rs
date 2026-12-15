//! PostHog Logs: a dedicated OpenTelemetry logger that exports only the lines
//! written through this module. The app's own `log` output (env_logger) is not
//! routed here and is untouched.
//!
//! [`init`] builds the exporter once at startup. A missing token leaves the
//! module inert (the missing-token error is already raised by
//! `analytics::init`, which reads the same variable). Emitting never blocks:
//! records are queued and sent in batches from the exporter's own thread, and
//! [`shutdown`] is the only place that waits, briefly, to flush.
//!
//! Lines must never carry secrets, request bodies or personal information; the
//! signed-in user is attached only as the stable `posthogDistinctId`.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use opentelemetry::logs::{AnyValue, LogRecord, Logger, LoggerProvider, Severity};
use opentelemetry_otlp::{LogExporter, Protocol, WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::logs::{SdkLogger, SdkLoggerProvider};

use crate::analytics::{DEFAULT_HOST, setting};

struct Sink {
    provider: SdkLoggerProvider,
    logger: SdkLogger,
}

static SINK: OnceLock<Sink> = OnceLock::new();

/// Build the exporter that sends this module's lines to PostHog Logs.
pub fn init() {
    let Some(token) = setting(
        std::env::var("POSTHOG_PROJECT_TOKEN").ok(),
        option_env!("POSTHOG_PROJECT_TOKEN"),
    ) else {
        return;
    };
    let host = setting(
        std::env::var("POSTHOG_HOST").ok(),
        option_env!("POSTHOG_HOST"),
    )
    .unwrap_or_else(|| DEFAULT_HOST.to_owned());
    let endpoint = format!("{}/i/v1/logs", host.trim_end_matches('/'));

    let headers = HashMap::from([("Authorization".to_owned(), format!("Bearer {token}"))]);
    let exporter = match LogExporter::builder()
        .with_http()
        .with_protocol(Protocol::HttpBinary)
        .with_endpoint(endpoint)
        .with_headers(headers)
        .build()
    {
        Ok(exporter) => exporter,
        Err(error) => {
            log::warn!("PostHog logs disabled, could not build the exporter: {error}");
            return;
        }
    };
    let provider = SdkLoggerProvider::builder()
        .with_resource(Resource::builder().with_service_name("luma-app").build())
        .with_batch_exporter(exporter)
        .build();
    // The logger comes from the provider built here, never from a global.
    let logger = provider.logger("luma-app");
    let _ = SINK.set(Sink { provider, logger });
}

/// Emit one INFO line with string attributes. A no-op when log export is not
/// configured; never blocks and never fails the caller.
pub fn info(body: &'static str, attributes: &[(&'static str, &str)]) {
    emit(Severity::Info, "INFO", body, attributes);
}

/// Emit one WARN line with string attributes (see [`info`]).
pub fn warn(body: &'static str, attributes: &[(&'static str, &str)]) {
    emit(Severity::Warn, "WARN", body, attributes);
}

fn emit(
    severity: Severity,
    text: &'static str,
    body: &'static str,
    attributes: &[(&'static str, &str)],
) {
    let Some(sink) = SINK.get() else {
        return;
    };
    let mut record = sink.logger.create_log_record();
    record.set_timestamp(SystemTime::now());
    record.set_observed_timestamp(SystemTime::now());
    record.set_severity_number(severity);
    record.set_severity_text(text);
    record.set_body(AnyValue::from(body));
    for (key, value) in attributes {
        record.add_attribute(*key, AnyValue::from(value.to_string()));
    }
    // Links the line to the person in PostHog; a stable id, never an email.
    if let Some(id) = crate::analytics::distinct_id() {
        record.add_attribute("posthogDistinctId", AnyValue::from(id));
    }
    sink.logger.emit(record);
}

/// Deliver queued lines and stop the exporter. Call once before the process
/// exits; it waits briefly and never fails the caller.
pub fn shutdown() {
    if let Some(sink) = SINK.get() {
        let _ = sink.provider.shutdown_with_timeout(Duration::from_secs(3));
    }
}
