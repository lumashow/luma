//! Python names a method; this decides which domain owns it and whether that
//! domain is in scope at all. Keeping the split here — rather than letting one
//! domain handler grow a second domain's methods — is what lets a cell with
//! no score open have `venue.render` and `perform.add` without `track.apply`.
//! Every cell with a venue has the venue, its Perform set and the `library`
//! domain, which is also how a turn opens the score it edits.

use std::future::Future;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use crate::agent_execution::library_host::LibraryHost;
use crate::agent_execution::perform_host::PerformHost;
use crate::agent_execution::track_host::TrackHost;
use crate::agent_execution::venue_host::VenueHost;
use crate::agent_execution::worker_process::{HostCallContext, HostCallError, HostCallHandler};
use crate::usage::{By, Event, Usage};

/// Longest any single host call may run, independent of the cell's own
/// deadline. A call that outlives it is a bug in the host, not patience owed
/// to the agent.
pub(crate) const MAX_HOST_CALL_DURATION: Duration = Duration::from_secs(30);

const HOST_CANCEL_POLL: Duration = Duration::from_millis(25);

/// One Python call owns its audio until the native turn takes it. Never
/// serialize recordings into the synced tool output or reuse them on replay.
#[derive(Clone, Default)]
pub(crate) struct Auditions(std::sync::Arc<std::sync::Mutex<AudioBatch>>);

#[derive(Default)]
struct AudioBatch {
    clips: Vec<String>,
    pcm_bytes: usize,
}

impl Auditions {
    pub(crate) fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().expect("auditions")).clips
    }

    fn push(&self, payload: Value) -> Result<Value, HostCallError> {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        // Mono 24 kHz 16-bit WAV, with a 44-byte header per excerpt.
        const MAX: usize = 30 * 48_000;
        let invalid = || {
            HostCallError::new(
                "invalid_audio",
                "expected a WAV excerpt of at most 30 seconds",
            )
        };
        let Value::String(data) = payload else {
            return Err(invalid());
        };
        if data.len() > (MAX + 44).div_ceil(3) * 4 {
            return Err(invalid());
        }
        let wav = STANDARD.decode(&data).map_err(|_| invalid())?;
        if wav.len() <= 44
            || wav.len() > MAX + 44
            || !wav.starts_with(b"RIFF")
            || &wav[8..16] != b"WAVEfmt "
            || wav[20..24] != [1, 0, 1, 0] // PCM, mono
            || wav[24..28] != 24_000_u32.to_le_bytes()
            || wav[34..36] != 16_u16.to_le_bytes()
            || &wav[36..40] != b"data"
            || wav[40..44] != ((wav.len() - 44) as u32).to_le_bytes()
            || !wav.len().is_multiple_of(2)
        {
            return Err(invalid());
        }
        let mut batch = self.0.lock().expect("auditions");
        let bytes = wav.len() - 44;
        if batch.clips.len() >= 8 || batch.pcm_bytes + bytes > 2 * MAX {
            return Err(HostCallError::new(
                "audio_limit",
                "at most 8 excerpts and 60 seconds per cell",
            ));
        }
        batch.pcm_bytes += bytes;
        batch.clips.push(data);
        Ok(Value::Null)
    }
}

/// Files follow the conversation. They are available even with no venue open.
pub struct ConversationFiles {
    pub runtime: tokio::runtime::Handle,
    pub pool: sqlx::SqlitePool,
    pub storage: crate::storage::StorageRoot,
    pub thread: String,
}

pub struct CellHost {
    files: ConversationFiles,
    pub(crate) auditions: Option<Auditions>,
    track: Option<std::sync::Arc<TrackHost>>,
    venue: Option<VenueHost>,
    perform: Option<PerformHost>,
    library: Option<LibraryHost>,
    usage: Usage,
}

impl CellHost {
    pub fn new(
        files: ConversationFiles,
        track: Option<std::sync::Arc<TrackHost>>,
        venue: Option<VenueHost>,
        perform: Option<PerformHost>,
        library: Option<LibraryHost>,
        usage: Usage,
    ) -> Self {
        Self {
            files,
            auditions: None,
            track,
            venue,
            perform,
            library,
            usage,
        }
    }

    fn route(
        &self,
        method: &str,
        payload: Value,
        context: &HostCallContext,
    ) -> Result<Value, HostCallError> {
        if method == "files.list" {
            context.check()?;
            let files = &self.files;
            return files.runtime.block_on(supervise(
                async {
                    crate::agent::attachment::list_files(&files.pool, &files.storage, &files.thread)
                        .await
                        .map_err(|msg| HostCallError::new("internal", msg))
                },
                context,
                call_limit(context)?,
            ));
        }
        if method == "audio.emit" {
            return self
                .auditions
                .as_ref()
                .ok_or_else(|| {
                    HostCallError::new("forbidden", "audio input is unavailable for this cell")
                })?
                .push(payload);
        }
        match method.split_once('.').map(|(domain, _)| domain) {
            Some("track") => match &self.track {
                Some(track) => track.handle(method, payload, context),
                None => Err(HostCallError::new(
                    "forbidden",
                    "this thread has no authored track in scope",
                )),
            },
            Some("venue") => match &self.venue {
                Some(venue) => venue.handle(method, payload, context),
                None => Err(HostCallError::new(
                    "forbidden",
                    "this thread has no venue in scope",
                )),
            },
            Some("perform") => match &self.perform {
                Some(perform) => perform.handle(method, payload, context),
                None => Err(HostCallError::new(
                    "forbidden",
                    "this conversation has no venue open, so no Perform set",
                )),
            },
            Some("library") => match &self.library {
                Some(library) => library.handle(method, payload, context),
                None => Err(HostCallError::new(
                    "forbidden",
                    "this thread has no venue in scope, so no tracks to open on one",
                )),
            },
            _ => Err(HostCallError::new(
                "unknown_method",
                format!("unknown host method {method:?}"),
            )),
        }
    }
}

impl HostCallHandler for CellHost {
    fn audio_input(&self) -> bool {
        self.auditions.is_some()
    }

    /// [`CellHost::route`], counted for [`crate::usage`]: what the agent
    /// changed, and the calls that were refused.
    fn handle(
        &self,
        method: &str,
        payload: Value,
        context: &HostCallContext,
    ) -> Result<Value, HostCallError> {
        let edit = edit(method, &payload);
        let answer = self.route(method, payload, context);
        match &answer {
            Ok(_) => {
                if let Some((area, what)) = edit {
                    self.usage.record(Event::edited(By::Agent, area, what));
                }
            }
            Err(error) if matches!(&*error.code, "unknown_method" | "cancelled") => {}
            Err(error) => self.usage.record(Event::command_failed(
                By::Agent,
                method,
                &error.code,
                &error.message,
            )),
        }
        answer
    }
}

/// The part of the app a method changes and the name that is counted under;
/// `None` for one that only reads. A setter called with nothing to set is a
/// read.
fn edit(method: &str, payload: &Value) -> Option<(&'static str, &'static str)> {
    let sets = || {
        payload
            .as_object()
            .is_some_and(|fields| fields.values().any(|value| !value.is_null()))
    };
    Some(match method {
        "library.import" => ("library", "import"),
        "track.score_apply" => ("score", "score_apply"),
        "venue.surface" if !payload["light"].is_null() => ("stage", "snap"),
        "venue.import_glb" => ("stage", "import_glb"),
        "venue.place" => ("stage", "place"),
        "venue.attach" => ("stage", "attach"),
        "venue.extend" => ("stage", "extend"),
        "venue.assembly" => ("stage", "assembly"),
        "venue.duplicate" => ("stage", "duplicate"),
        "venue.remove" => ("stage", "remove"),
        "venue.params" => ("stage", "params"),
        "venue.distribute" => ("stage", "distribute"),
        "venue.move" => ("stage", "move"),
        "venue.room" => ("stage", "room"),
        "venue.audience" if sets() => ("stage", "audience"),
        "venue.chain" => ("stage", "chain"),
        "venue.aim" => ("stage", "aim"),
        "venue.stamp" => ("stage", "stamp"),
        "venue.patch" => ("patch", "patch"),
        "venue.import_gdtf" => ("patch", "import_gdtf"),
        "venue.acquire_fixture" => ("patch", "acquire_fixture"),
        "venue.laser_window" if sets() => ("patch", "laser_window"),
        "venue.laser_settings" if sets() => ("patch", "laser_settings"),
        "venue.group" => ("groups", "group"),
        "venue.remove_group" => ("groups", "remove_group"),
        "venue.generate_groups" => ("groups", "generate_groups"),
        "venue.environment" if sets() => ("venue", "environment"),
        "venue.haze" if sets() => ("venue", "haze"),
        "perform.add" => ("perform", "add"),
        "perform.update" => ("perform", "update"),
        "perform.remove" => ("perform", "remove"),
        "perform.reorder" => ("perform", "reorder"),
        "perform.page" => ("perform", "page"),
        "perform.remove_page" => ("perform", "remove_page"),
        "perform.place" => ("perform", "place"),
        "perform.cell" => ("perform", "cell"),
        "perform.remove_cell" => ("perform", "remove_cell"),
        "perform.busk" => ("perform", "busk"),
        "perform.map_page" => ("perform", "map_page"),
        "perform.light" => ("perform", "light"),
        "perform.add_controller" => ("perform", "add_controller"),
        "perform.remove_controller" => ("perform", "remove_controller"),
        _ => return None,
    })
}

/// Cancellation is polled rather than awaited so that a host call which is
/// itself blocked in the database still stops within one poll of a Stop.
pub(crate) async fn supervise<T>(
    operation: impl Future<Output = Result<T, HostCallError>>,
    context: &HostCallContext,
    limit: Duration,
) -> Result<T, HostCallError> {
    tokio::pin!(operation);
    let timeout = tokio::time::sleep(limit);
    tokio::pin!(timeout);

    loop {
        tokio::select! {
            biased;
            result = &mut operation => break result,
            _ = &mut timeout => {
                break Err(HostCallError::new(
                    "timeout",
                    format!("host call exceeded {:.0}s", limit.as_secs_f64()),
                ));
            }
            _ = tokio::time::sleep(HOST_CANCEL_POLL) => {
                if context.is_cancelled() {
                    break Err(HostCallError::new(
                        "cancelled",
                        "the host call was cancelled",
                    ));
                }
            }
        }
    }
}

pub(crate) fn call_limit(context: &HostCallContext) -> Result<Duration, HostCallError> {
    Ok(context
        .remaining()
        .ok_or_else(|| HostCallError::new("timeout", "the cell deadline has expired"))?
        .min(MAX_HOST_CALL_DURATION))
}

pub(crate) fn decode<T: for<'de> Deserialize<'de>>(payload: Value) -> Result<T, HostCallError> {
    serde_json::from_value(payload)
        .map_err(|error| HostCallError::new("invalid_request", error.to_string()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::edit;

    #[test]
    fn looking_at_the_room_is_not_an_edit() {
        assert_eq!(edit("venue.render", &json!({ "time": 1.0 })), None);
        assert_eq!(edit("venue.haze", &json!({ "density": null })), None);
        assert!(edit("venue.haze", &json!({ "density": 0.2 })).is_some());
        assert!(edit("venue.attach", &json!({})).is_some());
    }
}
