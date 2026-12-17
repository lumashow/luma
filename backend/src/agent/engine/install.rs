//! Luma runs the vendor's documented installer, the same command a person
//! would paste into a terminal, and then looks for the CLI where Luma looks
//! for it when a turn starts ([`super::process`]). Nothing here runs unless
//! a person pressed Install; reading a service's state never does.

// Adapted from Zeron, MIT, (c) 2026 Wing: `crates/harness/src/install.rs`.

use super::{antigravity, catalog::Service, claude, codex, protocol, AgentError, Fault};
use std::time::Duration;

/// How long an installer may take: a download and, for npm, a dependency
/// tree.
const DEADLINE: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method {
    /// A script at a URL run by a shell, which needs `curl` and that shell.
    Shell(&'static str, &'static str),
    Npm(&'static str),
    PowerShell(&'static str),
}

impl Method {
    fn text(self) -> String {
        match self {
            Self::Shell(url, shell) => format!("curl -fsSL {url} | {shell}"),
            Self::PowerShell(script) => script.to_string(),
            Self::Npm(package) => format!("npm install -g {package}"),
        }
    }
}

// The vendors' own install commands, from their setup pages:
// https://code.claude.com/docs/en/setup
// https://github.com/openai/codex/blob/main/README.md
fn methods(service: Service) -> &'static [Method] {
    use Method::*;
    const CLAUDE_UNIX: &[Method] = &[Shell("https://claude.ai/install.sh", "bash")];
    const CLAUDE_WINDOWS: &[Method] = &[PowerShell("irm https://claude.ai/install.ps1 | iex")];
    const CODEX_UNIX: &[Method] = &[
        Shell("https://chatgpt.com/codex/install.sh", "sh"),
        Npm("@openai/codex"),
    ];
    const CODEX_WINDOWS: &[Method] = &[
        PowerShell("irm https://chatgpt.com/codex/install.ps1 | iex"),
        Npm("@openai/codex"),
    ];
    match service {
        Service::Claude if cfg!(windows) => CLAUDE_WINDOWS,
        Service::Claude => CLAUDE_UNIX,
        Service::Codex if cfg!(windows) => CODEX_WINDOWS,
        Service::Codex => CODEX_UNIX,
        Service::Antigravity | Service::OpenRouter | Service::Vercel | Service::Custom => &[],
    }
}

fn available(method: Method, has: &impl Fn(&str) -> bool) -> bool {
    match method {
        Method::Shell(_, shell) => has("curl") && has(shell),
        Method::Npm(_) => has("npm"),
        Method::PowerShell(_) => cfg!(windows),
    }
}

fn selected(service: Service) -> Option<Method> {
    let has = |name: &str| crate::runtime::user_path::find(name).is_some();
    methods(service)
        .iter()
        .copied()
        .find(|method| available(*method, &has))
}

pub fn can_install(service: Service) -> bool {
    selected(service).is_some()
}

pub fn manual_command(service: Service) -> Option<String> {
    methods(service).first().map(|method| method.text())
}

/// Dropping the
/// future stops the installer.
pub async fn install(service: Service, cwd: &std::path::Path) -> Result<(), AgentError> {
    let label = service.label();
    let Some(method) = selected(service) else {
        return Err(AgentError::Invalid(match manual_command(service) {
            Some(command) => {
                format!("Luma can't install {label} here. In a terminal, run: {command}")
            }
            None => format!("Luma can't install {label}"),
        }));
    };
    let mut command = installer(method)?;
    command
        .current_dir(cwd)
        .envs(crate::runtime::user_path::child_env_defaults())
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    command.env("PATH", crate::runtime::user_path::search_path());
    log::info!("[agent] installing {label}: {}", method.text());
    let output = tokio::time::timeout(DEADLINE, command.output())
        .await
        .map_err(|_| Fault::TimedOut.because(format!("{label} install did not finish")))?
        .map_err(|error| Fault::NotStarted.because(format!("{label} install: {error}")))?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        let said = said.lines().rev().find(|line| !line.trim().is_empty());
        return Err(Fault::Exited.because(format!(
            "{label} install failed: {}",
            said.map_or_else(|| output.status.to_string(), |line| line.trim().to_string())
        )));
    }
    if installed(service, cwd).await {
        return Ok(());
    }
    let (cli, dir) = where_it_lands(service);
    Err(Fault::NotInstalled.because(format!(
        "{label} installed, but Luma can't find `{cli}`. Add {dir} to your PATH and restart Luma."
    )))
}

fn installer(method: Method) -> Result<tokio::process::Command, AgentError> {
    use crate::runtime::{command::async_command, user_path::find};
    let tool = |name: &str| find(name).ok_or_else(|| protocol(format!("`{name}` not found")));
    Ok(match method {
        Method::Shell(url, shell) => {
            let mut command = async_command(tool(shell)?);
            command.args(["-c", &fetch_then_run(url, shell)]);
            command
        }
        Method::Npm(package) => {
            let mut command = async_command(tool("npm")?);
            command.args(["install", "-g", package]);
            command
        }
        Method::PowerShell(script) => {
            let mut command = async_command("powershell");
            command.args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                script,
            ]);
            command
        }
    })
}

/// The vendor's `curl … | shell`, as a script that fails when the download
/// does. A pipe reports only the shell's status, and a shell handed nothing
/// succeeds: a machine that could not reach the vendor was told the CLI had
/// installed and to fix its PATH.
fn fetch_then_run(url: &str, shell: &str) -> String {
    format!(
        r#"script=$(mktemp) || exit 1
if curl -fsSL '{url}' -o "$script"; then
    {shell} "$script"
    status=$?
else
    echo "the installer could not be downloaded. Check your connection and try again." >&2
    status=1
fi
rm -f "$script"
exit $status"#
    )
}

async fn installed(service: Service, cwd: &std::path::Path) -> bool {
    match service {
        Service::Claude => claude::version(cwd).await,
        Service::Codex => codex::version(cwd).await,
        Service::Antigravity => antigravity::version(cwd).await,
        Service::OpenRouter | Service::Vercel | Service::Custom => None,
    }
    .is_some()
}

fn where_it_lands(service: Service) -> (&'static str, &'static str) {
    match service {
        Service::Codex => ("codex", "~/.local/bin or npm's global bin"),
        Service::Antigravity => ("agy", "its install directory"),
        Service::Claude | Service::OpenRouter | Service::Vercel | Service::Custom => {
            ("claude", "~/.local/bin")
        }
    }
}

pub fn not_installed(message: &str) -> bool {
    message.contains(super::process::NOT_FOUND)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn the_first_method_the_machine_can_run_is_chosen() {
        let pick = |has: &dyn Fn(&str) -> bool| {
            methods(Service::Codex)
                .iter()
                .copied()
                .find(|method| available(*method, &has))
        };
        assert!(matches!(pick(&|_| true), Some(Method::Shell(..))));
        assert!(matches!(pick(&|name| name == "npm"), Some(Method::Npm(_))));
        assert_eq!(pick(&|_| false), None);
    }

    /// An installer that cannot be fetched is a failed install, one that
    /// fails is too, and one that runs reports its own success.
    #[cfg(unix)]
    #[test]
    fn an_install_succeeds_only_if_the_installer_was_fetched_and_ran() {
        let directory = tempfile::tempdir().unwrap();
        let run = |name: &str| {
            let url = format!("file://{}", directory.path().join(name).display());
            std::process::Command::new("sh")
                .args(["-c", &fetch_then_run(&url, "sh")])
                .output()
                .unwrap()
        };
        std::fs::write(directory.path().join("works.sh"), "exit 0\n").unwrap();
        std::fs::write(directory.path().join("fails.sh"), "exit 3\n").unwrap();

        assert!(run("works.sh").status.success());
        assert_eq!(run("fails.sh").status.code(), Some(3));
        let missing = run("missing.sh");
        assert!(!missing.status.success());
        assert!(String::from_utf8_lossy(&missing.stderr).contains("could not be downloaded"));
    }

    #[test]
    fn a_cli_service_has_a_command_to_show() {
        for service in [Service::Claude, Service::Codex] {
            assert!(manual_command(service).is_some(), "{service:?}");
        }
        for service in [Service::OpenRouter, Service::Vercel] {
            assert_eq!(manual_command(service), None);
            assert!(!can_install(service));
        }
    }

    #[test]
    fn a_missing_cli_is_told_from_other_failures() {
        let missing = format!(
            "Claude Code CLI (`claude`){} Install it or set LUMA_CLAUDE_EXECUTABLE.",
            super::super::process::NOT_FOUND
        );
        assert!(not_installed(&missing));
        assert!(!not_installed("Claude Code isn't signed in"));
    }
}
