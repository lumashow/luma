//! "Report a problem": what a person writes, with the log of what the app did
//! around it. Not in the command table: a person sends a report after reading
//! it. An agent only drafts one (`agent::tools::report`).

use crate::dispatch::AppServices;
use crate::error::CommandError;
use crate::usage::Hardware;

/// The most of the log a report carries. The server takes 200,000 characters
/// (`supabase/migrations/20261217120000_problem_reports.sql`).
const LOG_BYTES: usize = 100_000;

/// What a report says about the app: the build, the machine and the recent
/// log, as the person reads it and as it is sent.
pub async fn report_details(services: &AppServices) -> Result<String, CommandError> {
    let folder = services.storage.path().to_owned();
    let details = tokio::task::spawn_blocking(move || {
        let machine = Hardware::read((0, 0), 1.0);
        format!(
            "Luma {}\n{}, {} cores, {} GB\n\n{}",
            crate::build(),
            machine.os_version.as_str(),
            machine.cpu_cores,
            machine.ram_gb,
            without_names(&crate::logs::recent(&folder, LOG_BYTES)),
        )
    })
    .await
    .map_err(|error| format!("read the log: {error}"))?;
    Ok(details)
}

/// Send `note` and, where the person left them in, `details`.
pub async fn report_problem(
    services: &AppServices,
    note: String,
    details: Option<String>,
) -> Result<(), CommandError> {
    super::auth::account_rpc(
        services,
        "report_problem",
        serde_json::json!({ "note": note, "details": details }),
    )
    .await
}

/// `text` without what names the person or lets another in: the user folder
/// in a path, an email address, a key or a token. File and track names stay;
/// the dialog says so.
fn without_names(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(|c| word(c)) {
        let (between, from) = rest.split_at(start);
        out.push_str(between);
        let end = from.find(|c| !word(c)).unwrap_or(from.len());
        let (found, after) = from.split_at(end);
        out.push_str(if is_email(found) {
            "[email]"
        } else if is_secret(found) {
            "[key]"
        } else {
            found
        });
        rest = after;
    }
    out.push_str(rest);
    // `\\` is a Windows path inside quoted text.
    for (folder, end) in [
        ("/Users/", '/'),
        ("/home/", '/'),
        ("\\Users\\", '\\'),
        ("\\\\Users\\\\", '\\'),
    ] {
        out = without_user(&out, folder, end);
    }
    out
}

const fn word(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-' | '@')
}

/// `name@host.tld`; `package@1.2.3` is not one.
fn is_email(word: &str) -> bool {
    word.split_once('@').is_some_and(|(name, host)| {
        !name.is_empty()
            && host
                .trim_end_matches('.')
                .rsplit_once('.')
                .is_some_and(|(_, top)| {
                    top.len() > 1 && top.chars().all(|c| c.is_ascii_alphabetic())
                })
    })
}

/// A JSON web token or an API key, by how each begins.
fn is_secret(word: &str) -> bool {
    word.len() >= 20
        && ["eyJ", "sk-", "sk_", "sb_", "ghp_"]
            .iter()
            .any(|start| word.starts_with(start))
}

/// `text` with the name after each `folder` left out, up to the next `end` or
/// the end of the path.
fn without_user(text: &str, folder: &str, end: char) -> String {
    let mut parts = text.split(folder);
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        out.push_str(folder);
        let name = part
            .find(|c: char| c == end || matches!(c, '\n' | '"' | '\'' | ':'))
            .unwrap_or(part.len());
        if name > 0 {
            out.push_str("[user]");
        }
        out.push_str(&part[name..]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_does_not_name_whose_it_is() {
        for (said, sent) in [
            (
                "could not read /Users/sam/Music/song.mp3",
                "could not read /Users/[user]/Music/song.mp3",
            ),
            (
                "could not read /home/sam/song.mp3 and /home/sam/b.mp3",
                "could not read /home/[user]/song.mp3 and /home/[user]/b.mp3",
            ),
            (
                r"could not read C:\Users\Sam Lee\Music\song.mp3",
                r"could not read C:\Users\[user]\Music\song.mp3",
            ),
            (
                r#"{"path": "C:\\Users\\SAMLEE~1\\Temp\\a.wav"}"#,
                r#"{"path": "C:\\Users\\[user]\\Temp\\a.wav"}"#,
            ),
        ] {
            assert_eq!(without_names(said), sent);
        }
    }

    #[test]
    fn an_address_and_a_key_are_left_out() {
        let token = format!("eyJ{}", "a1B2".repeat(20));
        assert_eq!(
            without_names(&format!("sam.lee@example.com refused, Bearer {token}.")),
            "[email] refused, Bearer [key]"
        );
    }

    #[test]
    fn what_tells_a_failure_apart_stays() {
        let line = "claude-code@2.0.14: os error 5, HTTP 503 after 12ms — track 41f0 «Night Bloom»";
        assert_eq!(without_names(line), line);
    }
}
