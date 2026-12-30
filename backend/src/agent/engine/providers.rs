//! Everything is read from the CLI, each time it is asked for.

use super::{antigravity, catalog::Service, claude, codex, plan_usage, AgentError, Fault};
use serde::Serialize;
use std::path::Path;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Provider {
    pub service: Service,
    pub version: Option<String>,
    pub can_install: bool,
    pub account: Option<Account>,
    pub usage: Option<plan_usage::PlanUsage>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Account {
    /// The account's email, when the CLI says.
    pub name: Option<String>,
    /// The plan as its vendor names it: `Max 20×`, `ChatGPT Pro`.
    pub plan: Option<String>,
}

/// The services that run an installed CLI, in the picker's order.
pub fn services() -> impl Iterator<Item = Service> {
    Service::ALL
        .into_iter()
        .filter(|service| service.provider().is_none())
}

/// A CLI that has not answered by now is reported as it stands.
const TIMEOUT: Duration = Duration::from_secs(15);

/// Nothing here fails: a CLI that is missing,
/// signed out or slow is a provider with less to show.
pub async fn read(service: Service, cwd: &Path) -> Provider {
    let version = async {
        let version = match service {
            Service::Claude => claude::version(cwd).await,
            Service::Codex => codex::version(cwd).await,
            Service::Antigravity => antigravity::version(cwd).await,
            Service::OpenRouter | Service::Vercel | Service::Custom => None,
        };
        version.as_deref().and_then(version_number)
    };
    let account = account(service, cwd);
    let usage = async { logged(service, "usage", plan_usage::read(service, cwd).await) };
    let (version, account, usage) = tokio::join!(version, account, usage);
    Provider {
        service,
        can_install: version.is_none() && super::install::can_install(service),
        version,
        // A usage reading is only of the account that is signed in.
        usage: usage.filter(|_| account.is_some()),
        account,
    }
}

/// The account `service`'s CLI is signed in with; `None` when it is signed
/// out, not installed or does not answer.
async fn account(service: Service, cwd: &Path) -> Option<Account> {
    logged(service, "account", ask_account(service, cwd).await)
}

/// `Ok(None)` when the CLI says nobody is signed in.
async fn ask_account(service: Service, cwd: &Path) -> Result<Option<Account>, AgentError> {
    let account = async {
        match service {
            Service::Claude => claude::account(cwd).await,
            Service::Codex => codex::account(cwd).await,
            Service::Antigravity => antigravity::account(cwd).await,
            Service::OpenRouter | Service::Vercel | Service::Custom => Ok(None),
        }
    };
    flatten(tokio::time::timeout(TIMEOUT, account).await)
}

/// What a turn on `service` would fail for before it began: its CLI is not
/// installed, or nobody is signed in to it. A CLI that will not say is left
/// for the turn to find out about.
pub async fn unready(service: Service, cwd: &Path) -> Option<AgentError> {
    if service.provider().is_some() {
        return None;
    }
    match ask_account(service, cwd).await {
        Ok(None) => Some(Fault::SignedOut.because(format!(
            "{} isn't signed in. Sign in, then send.",
            service.label()
        ))),
        Err(
            error @ AgentError::Failed {
                fault: Fault::NotInstalled,
                ..
            },
        ) => Some(error),
        _ => None,
    }
}

/// The subscription agents a person who has not picked can fall back on, in
/// the order onboarding offers them.
const FALLBACKS: [Service; 2] = [Service::Claude, Service::Codex];

/// For a person who never picked an agent: a subscription agent that is
/// signed in, to run in place of `current`, which is not. `None` keeps
/// `current`, when it is signed in, is an API gateway, or nothing is.
pub async fn signed_in_instead(current: Service, cwd: &Path) -> Option<Service> {
    if current.provider().is_some() || account(current, cwd).await.is_some() {
        return None;
    }
    for service in FALLBACKS.into_iter().filter(|service| *service != current) {
        if account(service, cwd).await.is_some() {
            return Some(service);
        }
    }
    None
}

fn flatten<T>(
    result: Result<Result<Option<T>, AgentError>, tokio::time::error::Elapsed>,
) -> Result<Option<T>, AgentError> {
    result.unwrap_or_else(|_| Err(Fault::TimedOut.because("timed out")))
}

fn logged<T>(service: Service, what: &str, result: Result<Option<T>, AgentError>) -> Option<T> {
    result.unwrap_or_else(|error| {
        log::warn!("[agent] {} {what} unavailable: {error}", service.label());
        None
    })
}

pub(super) async fn version_output(mut command: tokio::process::Command) -> Option<String> {
    command.arg("--version").kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(5), command.output())
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// The number in what a CLI prints for `--version`: `2.1.327 (Claude Code)`,
/// `codex-cli 0.163.0`, `1.5.10`.
fn version_number(printed: &str) -> Option<String> {
    printed
        .split_whitespace()
        .find(|word| word.starts_with(|c: char| c.is_ascii_digit()) && word.contains('.'))
        .map(str::to_string)
}

/// A plan's id as its vendor writes the name: `max_20x` is `Max 20×`,
/// `prolite` is `Prolite`.
pub(super) fn plan_name(id: &str) -> String {
    id.split(['_', '-'])
        .filter(|word| !word.is_empty())
        .map(|word| match word.strip_suffix('x') {
            Some(times) if times.parse::<u32>().is_ok() => format!("{times}×"),
            _ => {
                let mut letters = word.chars();
                letters.next().map_or_else(String::new, |first| {
                    first.to_uppercase().chain(letters).collect()
                })
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_plans_read_as_their_vendors_write_them() {
        for (printed, number) in [
            ("2.1.327 (Claude Code)", "2.1.327"),
            ("codex-cli 0.163.0", "0.163.0"),
            ("1.5.10", "1.5.10"),
        ] {
            assert_eq!(version_number(printed).as_deref(), Some(number));
        }
        assert_eq!(version_number("command not found"), None);
        assert_eq!(plan_name("max_20x"), "Max 20×");
        assert_eq!(plan_name("prolite"), "Prolite");
        assert_eq!(plan_name("pro"), "Pro");
    }

    #[test]
    fn providers_are_the_cli_services() {
        assert!(services().all(|service| service.provider().is_none()));
        assert!(services().count() < Service::ALL.len());
    }
}
