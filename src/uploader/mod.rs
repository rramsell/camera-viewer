//! `camera-viewer uploader`: the only part that can use the Proton account. It runs in a
//! container of its own, takes finished files from the viewer over a private network,
//! and keeps each in memory just long enough to upload it.

pub mod cli;
mod enclosed;
pub mod framing;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::BytesMut;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::time::{timeout, Instant};

use crate::auth::same_secret;
use crate::problem::{Problem, Proton};
use crate::spool::{empty, Spool};
use cli::{Cli, Limits};
use framing::Unframer;

pub const PORT: u16 = 47655;
/// Shorter tokens are treated as none. `just setup` makes one of 64.
pub const MIN_TOKEN: usize = 32;
/// The viewer has the whole file before it starts to send it.
const BODY_WAIT: Duration = Duration::from_secs(60);
/// A save that was cancelled may take a moment to clear up.
const TURN_WAIT: Duration = Duration::from_secs(5);
/// How long an answer about the session is believed. Being signed out is asked about
/// every time, so that signing in is noticed.
const CHECK_AGE: Duration = Duration::from_secs(60);

pub struct Uploader {
    token: String,
    spool: PathBuf,
    cli: Cli,
    /// Held by the one save, or check of the session, that may use the tool.
    turn: tokio::sync::Mutex<()>,
    proton: Mutex<(Proton, Option<Instant>)>,
}

#[derive(Serialize, Deserialize)]
pub struct Status {
    pub proton: Proton,
}

/// The answer to a save: the size of the file in Proton Drive, or what went wrong.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Saved(u64),
    Problem(Problem),
}

impl Uploader {
    pub fn new(token: String, spool: PathBuf, cli: Cli) -> Arc<Self> {
        empty(&spool);
        Arc::new(Uploader {
            token,
            spool,
            cli,
            turn: tokio::sync::Mutex::new(()),
            proton: Mutex::new((Proton::Checking, None)),
        })
    }

    pub fn router(self: Arc<Self>) -> Router {
        Router::new()
            .route("/status", get(status))
            // Its size is limited as it arrives.
            .route("/save", post(save).layer(DefaultBodyLimit::disable()))
            .fallback(|| async { StatusCode::NOT_FOUND })
            .layer(from_fn_with_state(self.clone(), check_token))
            .with_state(self)
    }

    fn note(&self, proton: Proton) {
        *self.proton.lock().unwrap() = (proton, Some(Instant::now()));
    }

    async fn status(&self) -> Proton {
        // While a save is using the tool, its own outcome will tell.
        let turn = self.turn.try_lock();
        let (known, at) = *self.proton.lock().unwrap();
        let fresh = at.is_some_and(|at| at.elapsed() < CHECK_AGE);
        if turn.is_err() || (known == Proton::Connected && fresh) {
            return known;
        }
        let now = self.cli.check().await;
        self.note(now);
        now
    }

    async fn save(&self, body: Body) -> Result<u64, Problem> {
        let turn = timeout(TURN_WAIT, self.turn.lock()).await;
        let _turn = turn.map_err(|_| Problem::Busy)?;
        let spool = Spool::new(&self.spool);
        let (file, size) = self.receive(spool.0, body).await?;
        let result = self.cli.save(&file, size).await;
        match result {
            Ok(()) => self.note(Proton::Connected),
            Err(Problem::SignedOut) => self.note(Proton::SignedOut),
            Err(_) => {}
        }
        result.map(|()| size)
    }

    /// Keeps the file as it arrives, and gives it its name once it is whole. Nothing
    /// here reads the video in it: that is done where there is no session to steal.
    async fn receive(&self, dir: &Path, body: Body) -> Result<(PathBuf, u64), Problem> {
        let failed = |what: String| {
            eprintln!("could not keep a file: {what}");
            Problem::Processing
        };
        let unnamed = dir.join("video.mp4");
        let file = tokio::fs::File::create(&unnamed).await;
        let mut file = file.map_err(|e| failed(e.to_string()))?;

        let mut unframer = Unframer::default();
        let mut body = body.into_data_stream();
        let (mut video, mut size) = (Vec::new(), 0);
        // What has arrived until there is enough of it to see what it is.
        let mut start = BytesMut::new();
        while let Some(data) = timeout(BODY_WAIT, body.next())
            .await
            .map_err(|_| Problem::Timeout)?
        {
            // The viewer went away.
            let data = data.map_err(|_| Problem::Short)?;
            unframer
                .take(data, &mut video)
                .map_err(|e| failed(e.into()))?;
            for mut piece in video.drain(..) {
                if size == 0 {
                    start.extend_from_slice(&piece);
                    if start.len() < 8 {
                        continue;
                    }
                    if &start[4..8] != b"ftyp" {
                        return Err(failed("it is not an MP4".into()));
                    }
                    piece = start.split().freeze();
                }
                size += piece.len() as u64;
                let written = file.write_all(&piece).await;
                written.map_err(|e| failed(e.to_string()))?;
            }
        }
        let name = unframer.name().ok_or(Problem::Short)?;
        if size == 0 {
            return Err(failed("it is not an MP4".into()));
        }
        file.flush().await.map_err(|e| failed(e.to_string()))?;
        drop(file.into_std().await);
        let file = dir.join(name);
        std::fs::rename(&unnamed, &file).map_err(|e| failed(e.to_string()))?;
        Ok((file, size))
    }
}

/// Everything needs the token, even to learn that a route does not exist.
async fn check_token(State(uploader): State<Arc<Uploader>>, req: Request, next: Next) -> Response {
    let given = req.headers().get(header::AUTHORIZATION);
    let given = given.and_then(|v| v.to_str().ok()?.strip_prefix("Bearer "));
    let set = uploader.token.len() >= MIN_TOKEN;
    if set && given.is_some_and(|given| same_secret(given, &uploader.token)) {
        next.run(req).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}

async fn status(State(uploader): State<Arc<Uploader>>) -> Json<Status> {
    let proton = uploader.status().await;
    Json(Status { proton })
}

/// All of a save happens in here, so if the viewer cancels it or goes away, dropping
/// this kills Proton's tool and empties the spool.
async fn save(State(uploader): State<Arc<Uploader>>, body: Body) -> Response {
    let answer = match uploader.save(body).await {
        Ok(size) => Answer::Saved(size),
        Err(problem) => Answer::Problem(problem),
    };
    Json(answer).into_response()
}

/// Makes the key that locks the Proton session, the first time. It has no passphrase,
/// because nobody is there to type one after a restart.
async fn prepare_store() -> Result<(), String> {
    let store = std::env::var("PASSWORD_STORE_DIR").map_err(|_| "PASSWORD_STORE_DIR is not set")?;
    if Path::new(&store).join(".gpg-id").exists() {
        return Ok(());
    }
    const KEY: &str = "camera-viewer-uploader";
    let run = async |program: &str, args: &[&str]| {
        let mut command = Command::new(program);
        command.args(args).env_remove("UPLOADER_TOKEN");
        let output = command.stdin(Stdio::null()).output().await;
        let output = output.map_err(|e| format!("could not start {program}: {e}"))?;
        let why = String::from_utf8_lossy(&output.stderr).into_owned();
        output.status.success().then_some(()).ok_or(why)
    };
    if let Ok(home) = std::env::var("GNUPGHOME") {
        std::fs::create_dir_all(&home).map_err(|e| format!("{home}: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let private = std::fs::Permissions::from_mode(0o700);
            std::fs::set_permissions(&home, private).map_err(|e| format!("{home}: {e}"))?;
        }
    }
    // One may be left from a start that was interrupted.
    if run("gpg", &["--batch", "--list-secret-keys", KEY])
        .await
        .is_err()
    {
        let new = ["--batch", "--pinentry-mode", "loopback", "--passphrase", ""];
        let kind = ["--quick-generate-key", KEY, "default", "default", "never"];
        run("gpg", &[&new[..], &kind[..]].concat()).await?;
    }
    run("pass", &["init", KEY]).await
}

pub async fn run() -> Result<(), String> {
    let token = std::env::var("UPLOADER_TOKEN").unwrap_or_default();
    if token.trim().len() < MIN_TOKEN {
        eprintln!("saving is not set up: run `just setup`, then `just up`");
        // Stopping would only make Docker start it again and again.
        crate::stop_signal().await;
        return Ok(());
    }
    if enclosed::host_is_near().await {
        eprintln!("{}", enclosed::REFUSAL);
        crate::stop_signal().await;
        return Ok(());
    }
    prepare_store()
        .await
        .map_err(|e| format!("could not prepare the store for the Proton session: {e}"))?;
    if let Ok(cache) = std::env::var("PROTON_DRIVE_CACHE_DIR") {
        std::fs::create_dir_all(&cache).map_err(|e| format!("{cache}: {e}"))?;
    }
    let spool = std::env::var("SPOOL_DIR").unwrap_or_else(|_| "/spool".into());
    let cli = Cli {
        program: "proton-drive".into(),
        environment: Vec::new(),
        limits: Limits::default(),
    };
    let app = Uploader::new(token.trim().into(), spool.into(), cli).router();
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", PORT)).await;
    let listener = listener.map_err(|e| format!("could not listen: {e}"))?;
    println!("uploader ready");
    // Stops at once: a save under way is started again by the viewer.
    tokio::select! {
        served = axum::serve(listener, app) => served.map_err(|e| e.to_string()),
        () = crate::stop_signal() => Ok(()),
    }
}

#[cfg(test)]
pub mod fake;
#[cfg(test)]
mod tests;
