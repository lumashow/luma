//! A signed-in session written straight into the library's `state.db`.
//!
//! A real session comes from Supabase, which also mints the host proof that
//! binds it. The proof's whole contract is local (two hashes over exact
//! bytes, plus claims parsed from the token), so writing one here gives the
//! app what a sign-in would, as long as it never asks the server.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde_json::{Value, json};
use sha2::Digest as _;

/// Must match `config::SUPABASE_URL`: the issuer claim is compared with it.
const ISSUER: &str = "https://smuuycypmsutwrkpctws.supabase.co/auth/v1";

/// The made-up account the library belongs to. Every row carries it as its
/// `uid`, or the account would see none of them.
pub const PRINCIPAL: &str = "11111111-2222-3333-4444-555555555555";

/// Sign the library in as [`PRINCIPAL`], who has seen the camera tour.
pub async fn signed_in(dir: &Path) {
    let state = luma_lib::database::local::state::init_state_db_at(dir)
        .await
        .unwrap_or_else(|error| super::fail("open the state database", error));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let expires_at = now + 30 * 24 * 3600;
    let token = access_token(expires_at);
    let session = json!({
        "access_token": token,
        // Never spent: the app runs with the cloud off and does not refresh.
        "refresh_token": "sample-library",
        "token_type": "bearer",
        "expires_at": expires_at,
        "user": { "id": PRINCIPAL },
    })
    .to_string();
    let statements = [
        sqlx::query("INSERT INTO auth_session (key, value) VALUES ('supabase_session', ?)")
            .bind(session.clone()),
        sqlx::query(
            "INSERT INTO auth_principal_proof (
                singleton, user_id, session_sha256, access_token_sha256,
                jwt_sub, jwt_issuer, jwt_audience_json, jwt_expires_at,
                verified_at, proof_generation
             ) VALUES (1, ?, ?, ?, ?, ?, '[\"authenticated\"]', ?, ?, 'sample-library')",
        )
        .bind(PRINCIPAL)
        .bind(sha256(&session))
        .bind(sha256(&token))
        .bind(PRINCIPAL)
        .bind(ISSUER)
        .bind(expires_at)
        .bind(now),
        sqlx::query("INSERT INTO auth_session (key, value) VALUES (?, 'true')")
            .bind(format!("camera-tour:{PRINCIPAL}")),
    ];
    for statement in statements {
        statement
            .execute(&state.0)
            .await
            .unwrap_or_else(|error| super::fail("write the session", error));
    }
    state.0.close().await;
}

fn sha256(value: &str) -> String {
    format!("sha256:{:x}", sha2::Sha256::digest(value.as_bytes()))
}

/// A JWT the app can parse. Its signature is never checked (trust comes from
/// the proof beside it), so only the claims are real.
fn access_token(expires_at: i64) -> String {
    let encode = |value: &Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.to_string().as_bytes())
    };
    let header = encode(&json!({ "alg": "HS256", "typ": "JWT" }));
    let claims = encode(&json!({
        "sub": PRINCIPAL,
        "iss": ISSUER,
        "aud": ["authenticated"],
        "exp": expires_at,
    }));
    format!("{header}.{claims}.signature")
}
