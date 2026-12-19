//! Supabase Storage for tests: objects over HTTP, answered the way Storage
//! answers. Given the test stack's Postgres it decides like Storage too, by
//! touching `storage.objects` as the caller and letting the policies refuse.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

#[derive(Default)]
struct State {
    /// By `bucket/name`.
    objects: BTreeMap<String, Vec<u8>>,
    /// `METHOD bucket/name`, in order.
    requests: Vec<String>,
    refusals: VecDeque<(&'static str, u16)>,
}

pub(crate) struct FakeStorage {
    pub(crate) url: String,
    state: Arc<Mutex<State>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeStorage {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl FakeStorage {
    /// Admits everyone, or whoever the policies in `postgres` admit.
    pub(crate) async fn start(postgres: Option<sqlx::PgPool>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State::default()));
        let shared = Arc::clone(&state);
        let task = tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                tokio::spawn(answer(socket, Arc::clone(&shared), postgres.clone()));
            }
        });
        Self { url, state, task }
    }

    pub(crate) fn put(&self, object: &str, bytes: &[u8]) {
        let mut state = self.state.lock().unwrap();
        state.objects.insert(object.into(), bytes.into());
    }

    pub(super) fn object(&self, object: &str) -> Option<Vec<u8>> {
        self.state.lock().unwrap().objects.get(object).cloned()
    }

    /// Answer the next `method` request with `status`, and do nothing it asks.
    pub(crate) fn refuse(&self, method: &'static str, status: u16) {
        let mut state = self.state.lock().unwrap();
        state.refusals.push_back((method, status));
    }

    pub(super) fn count(&self, method: &str) -> usize {
        let state = self.state.lock().unwrap();
        let of = |request: &&String| request.starts_with(&format!("{method} "));
        state.requests.iter().filter(of).count()
    }
}

async fn answer(socket: TcpStream, state: Arc<Mutex<State>>, postgres: Option<sqlx::PgPool>) {
    let mut socket = BufReader::new(socket);
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let Ok(byte) = socket.read_u8().await else {
            return;
        };
        head.push(byte);
    }
    let head = String::from_utf8(head).unwrap();
    let header = |name: &str| {
        head.lines().find_map(|line| {
            let (key, value) = line.split_once(": ")?;
            key.eq_ignore_ascii_case(name).then(|| value.to_owned())
        })
    };
    let mut line = head.split(' ');
    let method = line.next().unwrap().to_owned();
    let object = line
        .next()
        .and_then(|path| path.strip_prefix("/storage/v1/object/"))
        .expect("an object path")
        .to_owned();
    let token = header("authorization").expect("a token");
    let length = header("content-length").map_or(0, |length| length.parse().unwrap());
    let mut body = vec![0; length];
    if socket.read_exact(&mut body).await.is_err() {
        return;
    }
    let refused = {
        let mut state = state.lock().unwrap();
        state.requests.push(format!("{method} {object}"));
        let next = state.refusals.iter().position(|(m, _)| *m == method);
        next.and_then(|at| state.refusals.remove(at))
    };
    let error = |code: &str| {
        let body = format!(r#"{{"statusCode":"{code}","message":"refused"}}"#);
        (400, body.into_bytes())
    };
    let (status, reply) = if let Some((_, status)) = refused {
        (status, b"refused".to_vec())
    } else if method == "POST" {
        assert_ne!(
            header("x-upsert").as_deref(),
            Some("true"),
            "files are immutable"
        );
        let there = state.lock().unwrap().objects.contains_key(&object);
        match admitted(&postgres, &token, &object, true).await {
            Ok(_) if there => error("409"),
            Ok(_) => {
                state.lock().unwrap().objects.insert(object, body);
                (200, b"{}".to_vec())
            }
            Err(code) => error(code),
        }
    } else {
        let bytes = state.lock().unwrap().objects.get(&object).cloned();
        match admitted(&postgres, &token, &object, false).await {
            Ok(()) => bytes.map_or_else(|| error("404"), |bytes| (200, bytes)),
            Err(code) => error(code),
        }
    };
    let head = format!(
        "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        reply.len()
    );
    let _ = socket.write_all(head.as_bytes()).await;
    if method != "HEAD" {
        let _ = socket.write_all(&reply).await;
    }
    let _ = socket.shutdown().await;
}

/// What Storage does with a request: the row in `storage.objects`, as the
/// account the token names.
async fn admitted(
    postgres: &Option<sqlx::PgPool>,
    token: &str,
    object: &str,
    create: bool,
) -> Result<(), &'static str> {
    let Some(postgres) = postgres else {
        return Ok(());
    };
    let claims = token.split('.').nth(1).expect("a JWT");
    let claims = String::from_utf8(URL_SAFE_NO_PAD.decode(claims).unwrap()).unwrap();
    let (bucket, name) = object.split_once('/').unwrap();
    let mut request = postgres.begin().await.unwrap();
    sqlx::query("select set_config('request.jwt.claims', $1, true)")
        .bind(claims)
        .execute(&mut *request)
        .await
        .unwrap();
    sqlx::query("set local role authenticated")
        .execute(&mut *request)
        .await
        .unwrap();
    if create {
        let created = sqlx::query("insert into storage.objects (bucket_id, name) values ($1, $2)")
            .bind(bucket)
            .bind(name)
            .execute(&mut *request)
            .await;
        match created {
            Ok(_) => request.commit().await.unwrap(),
            Err(sqlx::Error::Database(error)) => match error.code().as_deref() {
                Some("23505") => return Err("409"),
                Some("42501") => return Err("403"),
                _ => panic!("storage.objects: {error}"),
            },
            Err(error) => panic!("storage.objects: {error}"),
        }
        return Ok(());
    }
    let found: bool = sqlx::query_scalar(
        "select exists (select 1 from storage.objects where bucket_id = $1 and name = $2)",
    )
    .bind(bucket)
    .bind(name)
    .fetch_one(&mut *request)
    .await
    .unwrap();
    found.then_some(()).ok_or("404")
}
