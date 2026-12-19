//! "Contribute to fixture library": an author's `fixture.json` and `model.py`
//! become one public pull request, opened by the service in `lumashow/fixtures`
//! (`tools/contribute`, whose README is the contract).
//!
//! The sources are read once, so what [`submit`] sends is what [`read`]
//! returned and the person saw. They are text here and never run. [`submit`]
//! is deliberately no dispatch command: only the app's dialog can reach it,
//! never `luma-cli` or the agent.

use std::io::Read as _;
use std::path::Path;
use std::time::Duration;

use serde_json::json;

use crate::database::local::auth;
use crate::dispatch::AppServices;
use crate::error::CommandError;

/// The service's HTTPS address. `None` until it is deployed, which hides the
/// feature.
pub const ENDPOINT: Option<&str> = None;

/// What the service accepts in one request.
const MAX_BODY: usize = 256 * 1024;

const PULLS: &str = "https://github.com/lumashow/fixtures/pull/";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sources {
    pub fixture: String,
    pub model: String,
}

/// The request's body. Sending it is the consent, so nothing calls this before
/// the person has given it, except to measure.
fn body(sources: &Sources) -> String {
    json!({ "fixture": sources.fixture, "model": sources.model, "consent": true }).to_string()
}

/// Reads the chosen `fixture.json` and the `model.py` beside it.
pub fn read(fixture: &Path) -> Result<Sources, String> {
    if fixture.file_name() != Some("fixture.json".as_ref()) {
        return Err("Choose a file named fixture.json".into());
    }
    let sources = Sources {
        fixture: read_text(fixture)?,
        model: read_text(&fixture.with_file_name("model.py"))?,
    };
    if body(&sources).len() > MAX_BODY {
        return Err("The two files are too large to contribute (256 KiB together)".into());
    }
    Ok(sources)
}

/// A regular file, not a link to one, holding text that can be shown in full.
fn read_text(path: &Path) -> Result<String, String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let failed = |error: std::io::Error| format!("Could not read {name}: {error}");
    if !std::fs::symlink_metadata(path).map_err(failed)?.is_file() {
        return Err(format!("{name} must be a regular file, not a link"));
    }
    let mut text = String::new();
    std::fs::File::open(path)
        .map_err(failed)?
        .take(MAX_BODY as u64 + 1)
        .read_to_string(&mut text)
        .map_err(failed)?;
    if text.len() > MAX_BODY {
        return Err(format!("{name} is larger than 256 KiB"));
    }
    if text.trim().is_empty() {
        return Err(format!("{name} is empty"));
    }
    // Reject invisible formatting and direction controls in the source review.
    if text.chars().any(|c| {
        (c.is_control() && !"\n\r\t".contains(c))
            || matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' |
                '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' |
                '\u{e0000}'..='\u{e007f}')
    }) {
        return Err(format!("{name} has characters that cannot be shown"));
    }
    Ok(text)
}

/// Publishes `sources` as the signed-in account and answers the pull request's
/// address.
pub async fn submit(
    services: &AppServices,
    owner: Option<&str>,
    sources: Sources,
) -> Result<String, CommandError> {
    let url = ENDPOINT.ok_or_else(|| CommandError::Invalid("Contributions are not open".into()))?;
    // The account may change while the request waits to run or refreshes its token.
    let user = services.require_session().await?;
    let session = auth::get_current_auth(services.state_pool())
        .await?
        .filter(|session| owner == Some(user.as_str()) && session.principal.user_id == user)
        .ok_or_else(|| CommandError::Unauthorized(auth::SIGN_IN_REQUIRED.to_string()))?;
    let client = reqwest::Client::builder().https_only(true);
    post(client, url, &session.access_token, &sources)
        .await
        .map_err(CommandError::Internal)
}

async fn post(
    client: reqwest::ClientBuilder,
    url: &str,
    token: &str,
    sources: &Sources,
) -> Result<String, String> {
    const UNCERTAIN: &str =
        "Publication unconfirmed. Check github.com/lumashow/fixtures/pulls before trying again";
    let unanswered = |error: reqwest::Error| {
        log::warn!("contribution: {error}");
        UNCERTAIN.to_string()
    };
    let response = client
        // A redirect would carry the sources to an address nobody agreed to.
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(unanswered)?
        .post(url)
        .bearer_auth(token)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body(sources))
        .send()
        .await
        .map_err(unanswered)?;
    let status = response.status();
    let answer: serde_json::Value = response.json().await.unwrap_or_default();
    match answer["url"].as_str() {
        Some(url) if status == reqwest::StatusCode::OK && is_pull_request(url) => Ok(url.into()),
        // The service may already have published the files.
        _ if status.is_success() => Err(UNCERTAIN.into()),
        _ => Err(answer["error"].as_str().map_or_else(
            || format!("The contribution service answered {status}"),
            |error| error.chars().take(200).collect(),
        )),
    }
}

fn is_pull_request(url: &str) -> bool {
    url.strip_prefix(PULLS)
        .is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::net::TcpListener;

    use super::*;

    fn sources() -> Sources {
        Sources {
            fixture: "{\"id\": \"acme/new-light\"}\r\n".into(),
            model: "# café 💡\n\tpass\n".into(),
        }
    }

    #[test]
    fn reads_exactly_the_two_texts_and_refuses_what_cannot_be_shown_or_sent() {
        let dir = tempfile::tempdir().unwrap();
        let [fixture, model] = ["fixture.json", "model.py"].map(|name| dir.path().join(name));
        std::fs::write(&fixture, sources().fixture).unwrap();
        assert!(read(&fixture).unwrap_err().contains("model.py"));
        std::fs::write(&model, sources().model).unwrap();
        assert_eq!(read(&fixture), Ok(sources()));
        assert!(read(&model).is_err());

        let big = "x".repeat(MAX_BODY / 2 + 1);
        for refused in [
            &[0xff][..],
            b"a\0b",
            "a\u{200b}b".as_bytes(),
            "a\u{202e}b".as_bytes(),
            "a\u{e0061}b".as_bytes(),
            b" \n",
            &[b'x'; MAX_BODY + 1],
            big.as_bytes(),
        ] {
            std::fs::write(&model, refused).unwrap();
            std::fs::write(&fixture, &big).unwrap();
            assert!(read(&fixture).is_err());
        }

        #[cfg(unix)]
        {
            std::fs::write(&fixture, sources().fixture).unwrap();
            std::fs::remove_file(&model).unwrap();
            std::os::unix::fs::symlink(&fixture, &model).unwrap();
            assert!(read(&fixture).unwrap_err().contains("not a link"));
        }
    }

    /// Answers one request with `response`, on this machine, and returns what
    /// was asked alongside what [`post`] made of the answer.
    async fn exchange(response: String) -> (String, Result<String, String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut asked = Vec::new();
            let mut chunk = [0; 1024];
            // The body ends the request, and consent ends the body.
            while !asked.ends_with(b"}") {
                let read = stream.read(&mut chunk).unwrap();
                assert!(read > 0);
                asked.extend_from_slice(&chunk[..read]);
            }
            stream.write_all(response.as_bytes()).unwrap();
            String::from_utf8(asked).unwrap()
        });
        let client = reqwest::Client::builder().no_proxy();
        let answer = post(client, &url, "test-token", &sources()).await;
        (server.join().unwrap(), answer)
    }

    fn response(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    #[tokio::test]
    async fn posts_the_approved_texts_and_believes_only_a_pull_request_of_the_library() {
        let pull = format!("{PULLS}7");
        let ok = |url: &str| response("200 OK", &json!({ "url": url }).to_string());
        let (asked, answer) = exchange(ok(&pull)).await;
        assert_eq!(answer, Ok(pull.clone()));
        assert!(asked.contains("authorization: Bearer test-token\r\n"));
        let (_, sent) = asked.split_once("\r\n\r\n").unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(sent).unwrap(),
            json!({ "fixture": sources().fixture, "model": sources().model, "consent": true })
        );

        // Even an incomplete or unexpected success can mean a PR already exists.
        let cut = "HTTP/1.1 200 OK\r\ncontent-length: 99\r\nconnection: close\r\n\r\n{\"url\"";
        for uncertain in [
            cut.into(),
            response("200 OK", "<html>"),
            response("200 OK", "{}"),
            response("201 Created", &json!({ "url": pull }).to_string()),
            ok("https://github.com/someone/else/pull/7"),
            ok(&format!("{pull}/../../x")),
            ok(PULLS),
        ] {
            let said = exchange(uncertain).await.1.unwrap_err();
            assert!(
                said.contains("Check github.com/lumashow/fixtures/pulls"),
                "{said}"
            );
            assert!(said.contains("before trying again"), "{said}");
        }
        let refused = response("409 Conflict", r#"{"error":"already proposed"}"#);
        assert_eq!(exchange(refused).await.1, Err("already proposed".into()));
        // Nothing listens at the address it points to: following it would fail
        // differently.
        let moved = "HTTP/1.1 307 Temporary Redirect\r\nlocation: http://127.0.0.1:9/\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
        assert!(exchange(moved.into()).await.1.unwrap_err().contains("307"));
    }
}
