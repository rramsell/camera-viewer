//! Plays one of the DVR's recordings to a browser over a WebSocket.
//!
//! The DVR sends faster than real time and a WebSocket gives the page no way to
//! slow it down, so the page says how far it is ready to receive and the server
//! reads no further than that from the DVR. Everything between the two is a chain
//! of fixed-size buffers, so memory stays bounded however long a viewer pauses.
//!
//! All of a playback's work happens inside one future. Dropping it, for whatever
//! reason, closes the DVR connection and kills ffmpeg.

use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::rejection::QueryRejection;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use time::PrimitiveDateTime;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, watch};
use tokio::time::{interval, timeout, Instant};

use crate::config::Config;
use crate::dvr::clock::{format_time, from_micros, parse_time};
use crate::dvr::{Channel, Dvr, DvrError, Frame, Playback, Slot, MAX_FRAME};
use crate::mp4::{Segment, Splitter};
use crate::recordings::Starting;
use crate::stream::{log_stderr, CLOSE_SIGNED_OUT, FAST_PROBE, SEND_TIMEOUT};
use crate::{auth, AppState};

/// How far before the last frame to reopen a recording. The DVR starts at the first
/// keyframe after the time asked for, and they are a second apart.
const REOPEN_BEFORE: time::Duration = time::Duration::seconds(2);
/// Longer than any recording.
const MAX_RANGE: time::Duration = time::Duration::hours(24);
/// Seconds of video sent before the page first grants more, so that it starts sooner.
const FIRST_CREDIT: f64 = 10.0;
/// Frames used to measure the frame rate. Their times are rounded to about 33 ms,
/// which over 16 gaps is just little enough to tell 15 a second from 14 or 16.
const RATE_FRAMES: usize = 17;
/// Used only for a recording too short to measure.
const FALLBACK_RATE: u32 = 15;
/// The page is told when video time and DVR time come this far apart, in seconds.
const DRIFT: f64 = 0.5;
/// A browser that answers no ping for this long is gone. While paused, nothing else
/// would show it.
const PING: Duration = Duration::from_secs(20);
const GONE: Duration = Duration::from_secs(60);
/// ffmpeg should finish at once when its input ends; this is a backstop.
const FINISH_TIMEOUT: Duration = Duration::from_secs(20);
const CHUNK_SIZE: usize = 64 * 1024;
/// The page shows the message sent before this instead of reconnecting.
const CLOSE_FAILED: u16 = 4002;

/// What the server tells the page, other than video.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Note<'a> {
    /// Video follows, and its time 0 is `time` on the DVR's clock.
    Start {
        time: String,
        codec: &'a str,
        frame_rate: u32,
    },
    /// From `media` seconds on, count from `time` instead. Sent after a gap.
    Time {
        media: f64,
        time: String,
    },
    /// The whole range has been sent.
    End,
    Error {
        code: &'a str,
    },
}

impl Note<'_> {
    fn message(&self) -> Message {
        Message::Text(serde_json::to_string(self).unwrap_or_default().into())
    }
}

/// The only message the page sends: it is ready for video up to this time.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum Request {
    Credit { until: f64 },
}

/// Why a playback ended.
#[derive(Debug, PartialEq)]
enum Stop {
    Finished,
    SignedOut,
    /// The browser left. Nobody is there to be told more.
    Gone(&'static str),
    Dvr(DvrError),
    /// The range has no video.
    Empty,
    Paused,
    BadRequest,
    Ffmpeg(String),
}

impl Stop {
    fn code(&self) -> Option<&'static str> {
        match self {
            Stop::Finished | Stop::SignedOut | Stop::Gone(_) => None,
            Stop::Dvr(e) => Some(e.code()),
            Stop::Empty => Some("empty"),
            Stop::Paused => Some("paused"),
            Stop::BadRequest => Some("bad_request"),
            Stop::Ffmpeg(_) => Some("failed"),
        }
    }

    fn describe(&self) -> String {
        match self {
            Stop::Finished => "finished".into(),
            Stop::SignedOut => "signed out".into(),
            Stop::Gone(why) => (*why).into(),
            Stop::Dvr(e) => e.to_string(),
            Stop::Empty => "no video in that range".into(),
            Stop::Paused => "paused for too long".into(),
            Stop::BadRequest => "the page sent something unexpected".into(),
            Stop::Ffmpeg(e) => e.clone(),
        }
    }
}

impl From<DvrError> for Stop {
    fn from(e: DvrError) -> Self {
        Stop::Dvr(e)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Range {
    start: String,
    end: String,
}

impl Range {
    fn parse(&self) -> Option<(PrimitiveDateTime, PrimitiveDateTime)> {
        let (start, end) = (parse_time(&self.start)?, parse_time(&self.end)?);
        (start <= end && end - start <= MAX_RANGE).then_some((start, end))
    }
}

pub async fn ws_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(cam): Path<u32>,
    range: Result<Query<Range>, QueryRejection>,
    ws: WebSocketUpgrade,
) -> Response {
    let Some((token, _)) = auth::current_device(&state, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let known = state.cfg.cameras.contains(&cam);
    let Some(channel) = Channel::of_camera(cam).filter(|_| known) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some((start, end)) = range.ok().and_then(|q| q.parse()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let ws = ws.max_message_size(4096).max_frame_size(4096);
    ws.on_upgrade(async move |socket| {
        let source = Source {
            dvr: state.recordings.dvr.clone(),
            channel,
            next: start,
            end,
            last: None,
            slot: None,
            open: None,
        };
        relay(&state, &token, cam, source, socket).await;
    })
}

async fn relay(state: &AppState, token: &str, cam: u32, source: Source, socket: WebSocket) {
    let started = Instant::now();
    eprintln!("camera {cam}: playback opened");
    let (sink, incoming) = socket.split();
    let mut viewer = Viewer { sink, sent: 0 };
    let (grant, credit) = watch::channel(FIRST_CREDIT);

    let stop = tokio::select! {
        () = state.devices.signed_out(token) => Stop::SignedOut,
        stop = listen(incoming, grant) => stop,
        result = play(state, cam, source, credit, &mut viewer) => match result {
            Ok(()) => Stop::Finished,
            Err(stop) => stop,
        },
    };
    let (code, reason) = match &stop {
        Stop::Finished => (1000, "finished"),
        Stop::SignedOut => (CLOSE_SIGNED_OUT, "signed out"),
        other => (CLOSE_FAILED, other.code().unwrap_or_default()),
    };
    if !matches!(stop, Stop::Gone(_)) {
        let farewell = async {
            if let Some(code) = stop.code() {
                viewer.sink.send(Note::Error { code }.message()).await?;
            }
            let reason = reason.into();
            let close = Message::Close(Some(CloseFrame { code, reason }));
            viewer.sink.send(close).await
        };
        let _ = timeout(Duration::from_secs(1), farewell).await;
    }
    eprintln!(
        "camera {cam}: playback closed after {:.0}s, {} KB sent: {}",
        started.elapsed().as_secs_f64(),
        viewer.sent / 1024,
        stop.describe()
    );
}

/// Takes in what the page sends until it leaves.
async fn listen(mut incoming: SplitStream<WebSocket>, grant: watch::Sender<f64>) -> Stop {
    loop {
        let text = match timeout(GONE, incoming.next()).await {
            Err(_) => return Stop::Gone("browser stopped answering"),
            Ok(None | Some(Ok(Message::Close(_)))) => return Stop::Gone("browser closed"),
            Ok(Some(Err(_))) => return Stop::Gone("browser connection error"),
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => continue,
            Ok(Some(Ok(Message::Binary(_)))) => return Stop::BadRequest,
            Ok(Some(Ok(Message::Text(text)))) => text,
        };
        match serde_json::from_str(&text) {
            Ok(Request::Credit { until }) if until >= 0.0 => {
                grant.send_replace(until);
            }
            _ => return Stop::BadRequest,
        }
    }
}

struct Viewer {
    sink: SplitSink<WebSocket, Message>,
    sent: u64,
}

impl Viewer {
    /// Waits for the browser to accept the message, so nothing queues up here.
    async fn send(&mut self, message: Message) -> Result<(), Stop> {
        if let Message::Binary(b) = &message {
            self.sent += b.len() as u64;
        }
        match timeout(SEND_TIMEOUT, self.sink.send(message)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(Stop::Gone("browser connection dropped")),
            Err(_) => Err(Stop::Gone("browser stopped receiving for 10 s")),
        }
    }
}

/// A range of a recording, read through as many DVR connections as it takes.
struct Source {
    dvr: Arc<Dvr>,
    channel: Channel,
    /// Where to open the DVR's recording next.
    next: PrimitiveDateTime,
    end: PrimitiveDateTime,
    /// The DVR's time of the last frame read, in microseconds.
    last: Option<u64>,
    /// Held while the DVR is being read, and given back during a long pause.
    slot: Option<Slot>,
    open: Option<Playback>,
}

impl Source {
    /// The next frame, or `None` at the end. If the DVR drops the connection, tries
    /// once more from where it was.
    async fn frame(&mut self) -> Result<Option<Frame>, DvrError> {
        let mut retried = false;
        loop {
            match self.read().await {
                Err(DvrError::Lost) if !retried && self.last.is_some() => {
                    retried = true;
                    self.close();
                }
                Ok(Some(frame)) => {
                    self.last = Some(frame.time);
                    return Ok(Some(frame));
                }
                other => return other,
            }
        }
    }

    async fn read(&mut self) -> Result<Option<Frame>, DvrError> {
        if let Some(playback) = &mut self.open {
            return playback.next_frame().await;
        }
        let slot = match &mut self.slot {
            Some(slot) => slot,
            none => none.insert(self.dvr.viewer_slot().await?),
        };
        let playback = self.dvr.play(slot, self.channel, self.next, self.end);
        let playback = self.open.insert(playback.await?);
        // After reopening, the first frames have been seen before. They are the same
        // every time, so the rest follow on exactly.
        loop {
            let frame = playback.next_frame().await?;
            let seen = |f: &Frame| self.last.is_some_and(|last| f.time <= last);
            if !frame.as_ref().is_some_and(seen) {
                return Ok(frame);
            }
        }
    }

    /// Closes the DVR connection, to be opened again when the next frame is wanted.
    fn close(&mut self) {
        self.open = None;
        let reached = self.last.and_then(from_micros);
        if let Some(t) = reached.and_then(|t| t.replace_microsecond(0).ok()) {
            self.next = (t - REOPEN_BEFORE).clamp(self.next, self.end);
        }
    }

    /// Lets someone else use the DVR until the next frame is wanted.
    fn release(&mut self) {
        self.close();
        self.slot = None;
    }
}

async fn play(
    state: &AppState,
    cam: u32,
    mut source: Source,
    credit: watch::Receiver<f64>,
    viewer: &mut Viewer,
) -> Result<(), Stop> {
    let cfg = &state.cfg;
    let starting = state.recordings.playback_starting();
    let started = Instant::now();
    let opening = read_opening(&mut source).await?;
    let sampled = started.elapsed();
    let [session, connect, open] = source.open.as_ref().map(|p| p.took).unwrap_or_default();
    let first = opening.first().ok_or(Stop::Empty)?;
    let origin = first.time;
    let rate = frame_rate(&opening);
    let codec = first.codec().unwrap_or_else(|| cfg.codec.clone());
    let start = Note::Start {
        time: format_time(from_micros(origin).ok_or(Stop::Empty)?),
        codec: &codec,
        frame_rate: rate,
    };
    viewer.send(start.message()).await?;

    let mut ffmpeg = spawn_ffmpeg(cfg, cam, rate)
        .map_err(|e| Stop::Ffmpeg(format!("failed to start ffmpeg: {e}")))?;
    let pipes = ffmpeg.stdin.take().zip(ffmpeg.stdout.take());
    let (stdin, stdout) = pipes.ok_or_else(|| Stop::Ffmpeg("ffmpeg has no pipes".into()))?;
    let (notes, notes_in) = mpsc::channel(4);
    let fed = AtomicBool::new(false);
    let started = Started {
        _starting: starting,
        at: started,
        steps: format!(
            "camera {cam}: session {}, connect {}, open {}, first frames {}, start ffmpeg {}",
            session.as_millis(),
            connect.as_millis(),
            open.as_millis(),
            sampled.saturating_sub(session + connect + open).as_millis(),
            started.elapsed().saturating_sub(sampled).as_millis(),
        ),
    };
    let feed = Feed {
        source,
        rate: f64::from(rate),
        credit,
        notes,
        origin,
    };
    tokio::try_join!(
        async {
            feed.run(opening, stdin).await?;
            fed.store(true, Relaxed);
            Ok(())
        },
        send_video(stdout, ffmpeg, notes_in, viewer, &fed, started),
    )?;
    viewer.send(Note::End.message()).await
}

/// Reads enough frames to measure the frame rate, starting at a keyframe.
async fn read_opening(source: &mut Source) -> Result<Vec<Frame>, Stop> {
    let (mut frames, mut bytes) = (Vec::new(), 0);
    while frames.len() < RATE_FRAMES && bytes < MAX_FRAME {
        let Some(frame) = source.frame().await? else {
            break;
        };
        if frame.key || !frames.is_empty() {
            bytes += frame.data.len();
            frames.push(frame);
        }
    }
    Ok(frames)
}

/// Frames a second, from the frames' own times. Those are uneven (33, 66 and 100 ms
/// apart at 15 a second), so only an average over many is any use.
fn frame_rate(frames: &[Frame]) -> u32 {
    let gaps = frames
        .windows(2)
        .map(|w| w[1].time.saturating_sub(w[0].time));
    // Longer ones are breaks in the recording.
    let (mut total, mut count) = (0, 0);
    for gap in gaps.filter(|gap| (1..=1_000_000).contains(gap)) {
        total += gap;
        count += 1;
    }
    if total == 0 {
        return FALLBACK_RATE;
    }
    let rate = (count * 1_000_000 + total / 2) / total;
    u32::try_from(rate.clamp(1, 120)).unwrap_or(FALLBACK_RATE)
}

/// Moves frames from the DVR into ffmpeg, no faster than the page allows.
struct Feed {
    source: Source,
    rate: f64,
    credit: watch::Receiver<f64>,
    notes: mpsc::Sender<Message>,
    /// The DVR's time at video time 0, in microseconds.
    origin: u64,
}

impl Feed {
    /// Ends by closing ffmpeg's input, which makes it write out what it still holds.
    async fn run(mut self, opening: Vec<Frame>, mut stdin: ChildStdin) -> Result<(), Stop> {
        let mut opening = opening.into_iter();
        let mut count = 0u32;
        loop {
            let media = f64::from(count) / self.rate;
            self.wait_for_credit(media).await?;
            let frame = match opening.next() {
                Some(frame) => frame,
                None => match self.source.frame().await? {
                    Some(frame) => frame,
                    None => return Ok(()),
                },
            };
            self.note_drift(media, frame.time).await;
            let written = stdin.write_all(&frame.data).await;
            written.map_err(|e| Stop::Ffmpeg(format!("ffmpeg stopped reading: {e}")))?;
            count = count.saturating_add(1);
        }
    }

    async fn wait_for_credit(&mut self, media: f64) -> Result<(), Stop> {
        let timing = self.source.dvr.timing;
        let enough = |until: &f64| *until > media;
        if let Ok(granted) = timeout(timing.release, self.credit.wait_for(enough)).await {
            return granted.map(drop).map_err(|_| Stop::Gone("browser closed"));
        }
        // Reopening is exact and quick, so a long pause need not keep a place that
        // someone else could use.
        self.source.release();
        match timeout(timing.paused, self.credit.wait_for(enough)).await {
            Ok(granted) => granted.map(drop).map_err(|_| Stop::Gone("browser closed")),
            Err(_) => Err(Stop::Paused),
        }
    }

    /// ffmpeg spaces frames evenly, so a break in the recording would make every
    /// later time wrong unless the page is told.
    async fn note_drift(&mut self, media: f64, time: u64) {
        let shown = self.origin as f64 / 1e6 + media;
        let drift = time as f64 / 1e6 - shown;
        if drift.abs() < DRIFT {
            return;
        }
        if let Some(t) = from_micros(time) {
            self.origin = time.saturating_sub((media * 1e6) as u64);
            let time = format_time(t);
            let _ = self.notes.send(Note::Time { media, time }.message()).await;
        }
    }
}

fn spawn_ffmpeg(cfg: &Arc<Config>, cam: u32, rate: u32) -> std::io::Result<Child> {
    // Raw H.264 has no times, and ffmpeg's guesses go wrong after the first keyframe
    // interval, so they are set from the frame number. The DVR never reorders frames.
    let times = format!("setts=ts=N/{rate}/TB:duration=1/{rate}/TB");
    let rate = rate.to_string();
    let mut args = vec!["-hide_banner", "-loglevel", "error"];
    args.extend(["-f", "h264", "-framerate", &rate]);
    args.extend(FAST_PROBE);
    args.extend([
        "-i",
        "pipe:0",
        "-an",
        "-c:v",
        "copy",
        "-bsf:v",
        &times,
        "-f",
        "mp4",
        "-movflags",
        "+frag_keyframe+empty_moov+default_base_moof",
        "-frag_duration",
        "500000",
        "pipe:1",
    ]);
    let mut child = Command::new("ffmpeg")
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    if let Some(stderr) = child.stderr.take() {
        log_stderr(stderr, format!("camera {cam} (playback)"), cfg.clone());
    }
    Ok(child)
}

/// Dropped at the first video. For the log, says where the time before it went.
struct Started {
    _starting: Starting,
    at: Instant,
    steps: String,
}

/// Sends ffmpeg's output to the browser, reading no more until each part is accepted.
async fn send_video(
    mut stdout: ChildStdout,
    ffmpeg: Child,
    mut notes: mpsc::Receiver<Message>,
    viewer: &mut Viewer,
    fed: &AtomicBool,
    started: Started,
) -> Result<(), Stop> {
    // Moved here so that it is dropped, and so killed, before its output is closed.
    // Otherwise it would log errors about that whenever a viewer leaves.
    let mut ffmpeg = ffmpeg;
    let mut splitter = Splitter::default();
    let mut ping = interval(PING);
    let mut heard = Instant::now();
    let mut started = Some(started);
    loop {
        splitter.buffer().reserve(CHUNK_SIZE);
        tokio::select! {
            read = stdout.read_buf(splitter.buffer()) => match read {
                Ok(0) if fed.load(Relaxed) => {
                    let _ = timeout(FINISH_TIMEOUT, ffmpeg.wait()).await;
                    return Ok(());
                }
                Ok(0) => return Err(Stop::Ffmpeg("ffmpeg stopped early".into())),
                Ok(_) => heard = Instant::now(),
                Err(e) => return Err(Stop::Ffmpeg(format!("error reading ffmpeg output: {e}"))),
            },
            Some(note) = notes.recv() => viewer.send(note).await?,
            _ = ping.tick() => {
                if fed.load(Relaxed) && heard.elapsed() > FINISH_TIMEOUT {
                    return Err(Stop::Ffmpeg("ffmpeg did not finish".into()));
                }
                viewer.send(Message::Ping(bytes::Bytes::new())).await?;
            }
        }
        while let Some(segment) = splitter.next_segment().map_err(Stop::Ffmpeg)? {
            let first = matches!(segment, Segment::Fragment { .. });
            let (Segment::Init(bytes) | Segment::Fragment { bytes, .. }) = segment;
            viewer.send(Message::Binary(bytes)).await?;
            if let Some(s) = started.take_if(|_| first) {
                let total = s.at.elapsed().as_millis();
                eprintln!("{}: first video after {total} ms", s.steps);
            }
        }
    }
}

#[cfg(test)]
#[path = "replay_tests.rs"]
mod tests;
