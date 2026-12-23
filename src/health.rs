//! What the Admin view shows about how things are going. All of it is already known here:
//! asking starts no stream, no login and no search.

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;

use crate::pages::{one_line, version};
use crate::problem::Proton;
use crate::AppState;

static RUNNING: AtomicUsize = AtomicUsize::new(0);

/// Counts one ffmpeg for as long as it is kept.
pub struct Running(());

impl Running {
    pub fn new() -> Self {
        RUNNING.fetch_add(1, Relaxed);
        Running(())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, Relaxed);
    }
}

/// Times are seconds: `..._ago`, or a length.
#[derive(Serialize)]
struct Health {
    version: &'static str,
    build: &'static str,
    uptime: u64,
    ffmpeg: usize,
    recorder: Recorder,
    cameras: Vec<Camera>,
    saves: Saves,
}

#[derive(Serialize)]
struct Recorder {
    /// Live video, on port 554.
    live: Part,
    /// Recordings, on `port`.
    recordings: Part,
    port: u16,
    /// Recordings being played, and how many may be at once.
    playing: usize,
    places: usize,
}

/// How one side of the recorder did when last used.
#[derive(Serialize, Default, Debug, PartialEq)]
pub struct Part {
    /// `ok`, `connected`, `connecting`, `trouble`, or `unknown` if not used yet.
    pub state: &'static str,
    pub ok_ago: Option<u64>,
    /// One of the recordings API's codes.
    pub error: Option<&'static str>,
    pub detail: Option<String>,
    pub retry_in: Option<u64>,
}

#[derive(Serialize)]
struct Camera {
    id: u32,
    name: String,
    /// `live` while video arrives, `starting`, `ok`, `trouble`, or `unknown`.
    state: &'static str,
    watching: usize,
    streams: Vec<Stream>,
    /// Since the last video or picture.
    seen_ago: Option<u64>,
    picture_ago: Option<u64>,
    trouble: Option<String>,
    trouble_ago: Option<u64>,
}

#[derive(Serialize)]
struct Stream {
    quality: &'static str,
    viewers: usize,
    running: u64,
    last_video_ago: Option<f64>,
    pictures_per_second: Option<f64>,
    kilobits_per_second: Option<u64>,
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq)]
pub struct Saves {
    pub proton: Proton,
    pub waiting: usize,
    pub needs_attention: usize,
    /// How long the oldest unfinished one has been waiting.
    pub oldest_ago: Option<u64>,
    pub last_saved_ago: Option<u64>,
}

/// Video that is this late is no longer called live.
const LATE: Duration = Duration::from_secs(5);

fn tenth(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

fn camera(state: &AppState, id: u32) -> Camera {
    let (streams, past) = state.feeds.health(id);
    let (picture, picture_trouble) = state.snapshots.health(id);
    let seen = past.video.max(picture);
    // Whatever worked last has the last word.
    let troubles = past.trouble.into_iter().chain(picture_trouble);
    let trouble = troubles
        .filter(|t| seen.is_none_or(|seen| t.0 > seen))
        .max_by_key(|t| t.0);
    let arriving = |s: &crate::feed::Stream| s.quiet.is_some_and(|q| q < LATE);
    let now = if streams.iter().any(arriving) {
        "live"
    } else if trouble.is_some() || streams.iter().any(|s| s.running > 2 * LATE) {
        "trouble"
    } else if !streams.is_empty() {
        "starting"
    } else if seen.is_some() {
        "ok"
    } else {
        "unknown"
    };
    let ago = |t: Instant| t.elapsed().as_secs();
    Camera {
        id,
        name: state.names.get(id),
        state: now,
        watching: streams.iter().map(|s| s.viewers).sum(),
        seen_ago: seen.map(ago),
        picture_ago: picture.map(ago),
        trouble_ago: trouble.as_ref().map(|t| ago(t.0)),
        trouble: trouble.map(|t| one_line(&t.1)),
        streams: streams
            .iter()
            .map(|s| Stream {
                quality: s.quality.label(),
                viewers: s.viewers,
                running: s.running.as_secs(),
                last_video_ago: s.quiet.map(|q| tenth(q.as_secs_f64())),
                pictures_per_second: s.rate.map(|r| tenth(r.0)),
                kilobits_per_second: s.rate.map(|r| (r.1 / 1000.0) as u64),
            })
            .collect(),
    }
}

/// The live side of the recorder is in trouble only if no camera works.
fn live_part(cameras: &[Camera]) -> Part {
    let known = || cameras.iter().filter(|c| c.state != "unknown");
    let state = if known().any(|c| c.state != "trouble") {
        "ok"
    } else if known().count() > 0 {
        "trouble"
    } else {
        "unknown"
    };
    Part {
        state,
        ok_ago: cameras.iter().filter_map(|c| c.seen_ago).min(),
        ..Part::default()
    }
}

pub async fn handler(State(state): State<AppState>) -> Response {
    let ids = state.cfg.cameras.iter();
    let cameras: Vec<_> = ids.map(|&id| camera(&state, id)).collect();
    let (playing, places) = state.recordings.dvr.playing();
    Json(Health {
        version: env!("CARGO_PKG_VERSION"),
        build: version(),
        uptime: state.started.elapsed().as_secs(),
        ffmpeg: RUNNING.load(Relaxed),
        recorder: Recorder {
            live: live_part(&cameras),
            recordings: state.recordings.dvr.health(),
            port: state.cfg.dvr_port,
            playing,
            places,
        },
        cameras,
        saves: state.saves.health(),
    })
    .into_response()
}
