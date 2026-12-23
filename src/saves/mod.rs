//! Saving recordings to Proton Drive.
//!
//! The DVR is the only place where a recording is kept. A job on disk only says what to
//! fetch, and every attempt fetches the video again, so nothing of it is ever left here.
//! One job runs at a time.

mod fetch;
mod film;
mod job;

use std::collections::HashSet;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State as AxumState};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::future::BoxFuture;
use futures_util::FutureExt;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::PrimitiveDateTime;
use tokio::sync::Notify;
use tokio::time::{sleep_until, Instant};

use crate::auth::{self, not_saved};
use crate::config::Config;
use crate::dvr::clock::{format_time, parse_time};
use crate::dvr::Dvr;
use crate::files::Writer;
use crate::health;
use crate::problem::{Problem, Proton, Response as Policy};
use crate::uploader::MIN_TOKEN;
use crate::AppState;
use fetch::Fetcher;
#[cfg(test)]
pub use fetch::Gaps;
use job::{label, Jitter, Job, State};

/// The longest that can be saved at once.
pub const MAX_LENGTH: time::Duration = time::Duration::minutes(15);
/// Unfinished jobs.
const MAX_QUEUED: usize = 100;
/// Of those, the most that were asked for on one device, so that a lost phone cannot keep
/// the others from saving anything.
const MAX_FROM_ONE: usize = 40;
/// Finished jobs that are remembered, so that saving again finds them.
const MAX_FINISHED: usize = 300;
/// How soon to look again at a recording that may be growing.
const GROWING: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 30_000 });
/// How often to look whether Proton is signed in again, or has room again.
const SIGNED_OUT: Duration = Duration::from_secs(60);
const FULL: Duration = Duration::from_secs(3600);
/// A job that has failed for this long may need someone to look at it.
const ATTENTION: u64 = 24 * 3600;
/// The state of Proton shown to people is refreshed when older than this, sooner if
/// something is wrong with it, since somebody may be putting it right.
const PROTON_AGE: Duration = Duration::from_secs(60);
const TROUBLE_AGE: Duration = Duration::from_secs(8);

/// News of the job being worked on.
enum Report {
    Fetching,
    Uploading,
    /// Proton has this file, which holds the video up to a time.
    Sent {
        file: String,
        reached: u64,
        /// What it leaves out, in milliseconds.
        missing: u64,
    },
    Growing(PrimitiveDateTime),
    Longer(PrimitiveDateTime),
    Break(u64),
}

type Reporter<'a> = &'a (dyn Fn(Report) + Send + Sync);

/// Takes a job's video from the DVR to Proton. Replaced in tests of the queue.
trait Courier: Send + Sync {
    /// Dropping the answer cancels the work.
    fn deliver<'a>(&'a self, job: Job, report: Reporter<'a>) -> BoxFuture<'a, Result<(), Problem>>;
    fn proton(&self) -> BoxFuture<'_, Proton>;
}

pub struct Saves {
    /// `None` without a token for the uploader.
    courier: Option<Box<dyn Courier>>,
    queue: Mutex<Queue>,
    /// Something changed that the worker may be waiting for.
    changed: Notify,
    writer: Writer,
    clock: Box<dyn Fn() -> u64 + Send + Sync>,
}

struct Queue {
    /// Oldest first.
    jobs: Vec<Job>,
    /// Set while no job can do any good, with when to look again.
    pause: Option<(Problem, Instant)>,
    /// The job being worked on, and how to stop it.
    working: Option<(String, Arc<Notify>)>,
    proton: Proton,
    proton_at: Option<Instant>,
    asking: bool,
    jitter: Jitter,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    version: u32,
    jobs: Vec<Job>,
}

impl Queue {
    /// Whether one more job may wait, for this camera and range and from this device.
    fn admit(
        &self,
        (camera, start, end): (u32, PrimitiveDateTime, PrimitiveDateTime),
        by: &str,
    ) -> Result<(), Refusal> {
        let waiting = || self.jobs.iter().filter(|j| !j.state.finished());
        if waiting().any(|j| j.holds(camera, start, end)) {
            return Err(Refusal::AlreadyWaiting);
        }
        let mine = waiting().filter(|j| j.by == by).count();
        if waiting().count() >= MAX_QUEUED || mine >= MAX_FROM_ONE {
            return Err(Refusal::QueueFull);
        }
        Ok(())
    }
}

/// What the worker should do next.
enum Step {
    Work(Box<Job>, Arc<Notify>),
    AskProton,
    WaitUntil(Option<Instant>),
}

fn unix_time() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| d.as_secs())
}

fn random() -> u64 {
    let mut bytes = [0; 8];
    SystemRandom::new()
        .fill(&mut bytes)
        .expect("the operating system's random number generator is available");
    u64::from_ne_bytes(bytes)
}

/// Reads the jobs left by an earlier run. Whatever was unfinished starts over.
fn load(path: &str) -> Vec<Job> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            eprintln!("could not read {path}: {e}");
            return Vec::new();
        }
    };
    let mut jobs = match serde_json::from_str::<Stored>(&text) {
        Ok(stored) => stored.jobs,
        Err(e) => {
            eprintln!("could not understand {path}, so it was set aside: {e}");
            let _ = std::fs::rename(path, format!("{path}.bad"));
            return Vec::new();
        }
    };
    for job in jobs.iter_mut().filter(|j| !j.state.finished()) {
        job.state = State::Queued;
    }
    jobs
}

impl Saves {
    pub fn new(cfg: &Config, dvr: &Arc<Dvr>) -> Arc<Self> {
        let wanted = cfg.uploader_token.len() >= MIN_TOKEN;
        if wanted && cfg.spool.is_empty() {
            eprintln!("saving is off: SPOOL_DIR must name a folder that is kept in memory");
        }
        let courier = (wanted && !cfg.spool.is_empty()).then(|| {
            Box::new(Fetcher::new(
                dvr.clone(),
                &cfg.uploader,
                &cfg.uploader_token,
                cfg.spool.as_ref(),
            )) as Box<dyn Courier>
        });
        let path = format!("{}/saves.json", cfg.data_dir);
        // In tests the first waits are long, so that a page has time to show them.
        let seed = if cfg!(test) { 1825 } else { random() };
        Self::build(&path, courier, Box::new(unix_time), seed)
    }

    fn build(
        path: &str,
        courier: Option<Box<dyn Courier>>,
        clock: Box<dyn Fn() -> u64 + Send + Sync>,
        seed: u64,
    ) -> Arc<Self> {
        let proton = match courier {
            Some(_) => Proton::Checking,
            None => Proton::NotSetUp,
        };
        Arc::new(Saves {
            courier,
            queue: Mutex::new(Queue {
                jobs: load(path),
                pause: None,
                working: None,
                proton,
                proton_at: None,
                asking: false,
                jitter: Jitter::new(seed),
            }),
            changed: Notify::new(),
            writer: Writer::start(path.to_string(), "the list of saves"),
            clock,
        })
    }

    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap()
    }

    /// Call after every change. Forgets the oldest finished jobs.
    fn store(&self, queue: &mut Queue) {
        let finished = queue.jobs.iter().filter(|j| j.state.finished());
        let mut finished: Vec<_> = finished.map(|j| (j.updated, j.id.clone())).collect();
        if finished.len() > MAX_FINISHED {
            finished.sort_unstable();
            finished.truncate(finished.len() - MAX_FINISHED);
            let old: HashSet<_> = finished.into_iter().map(|f| f.1).collect();
            queue.jobs.retain(|j| !old.contains(&j.id));
        }
        let jobs = queue.jobs.clone();
        let stored = serde_json::to_string(&Stored { version: 1, jobs });
        self.writer.submit(stored.unwrap_or_default());
        self.changed.notify_one();
    }

    /// Waits until the list on disk is up to date.
    pub fn flush(&self) {
        self.writer.flush();
    }

    /// Changes one job. Returns it as it is now, or `None` if there is no such job.
    fn change(&self, id: &str, change: impl FnOnce(&mut Job, &mut Queue)) -> Option<Job> {
        let mut queue = self.lock();
        let at = queue.jobs.iter().position(|j| j.id == id)?;
        let mut job = queue.jobs[at].clone();
        change(&mut job, &mut queue);
        // The change may have touched every job.
        if job != queue.jobs[at] || job.due != queue.jobs[at].due {
            job.updated = (self.clock)();
            queue.jobs[at] = job.clone();
            self.store(&mut queue);
        }
        Some(job)
    }

    // ---- Asked for by people

    /// Adds a job, or finds the one for the same range.
    fn add(
        &self,
        camera: u32,
        name: &str,
        (start, end): (PrimitiveDateTime, PrimitiveDateTime),
        whole: bool,
        by: &str,
    ) -> Result<Job, Refusal> {
        let mut queue = self.lock();
        let same = |j: &&Job| (j.camera, j.start, j.end) == (camera, start, end);
        let found = queue.jobs.iter().find(same).cloned();
        let revive = found
            .as_ref()
            .is_some_and(|j| matches!(j.state, State::Failed | State::Cancelled));
        if let Some(job) = found.as_ref().filter(|_| !revive) {
            return Ok(job.clone());
        }
        if let Some(job) = found {
            drop(queue);
            return self.retry(&job.id, by);
        }
        queue.admit((camera, start, end), by)?;
        let now = (self.clock)();
        let paused = queue.pause.map(|(why, _)| why);
        let job = Job {
            id: format!("{:08x}", random() >> 32),
            camera,
            label: label(name, camera),
            start,
            end,
            whole,
            state: match paused {
                Some(_) => State::Paused,
                None => State::Queued,
            },
            error: paused,
            attempts: 0,
            created: now,
            updated: now,
            failing_since: None,
            files: Vec::new(),
            reached: None,
            breaks: Vec::new(),
            missing: 0,
            by: by.to_string(),
            mismatches: 0,
            seen_end: None,
            due: None,
        };
        queue.jobs.push(job.clone());
        self.store(&mut queue);
        Ok(job)
    }

    /// Tries a job now instead of later, or does one that is done all over again. One that
    /// is under way stays so.
    fn retry(&self, id: &str, by: &str) -> Result<Job, Refusal> {
        let mut admitted = Ok(());
        let now = (self.clock)();
        let job = self.change(id, |job, queue| {
            if job.state.active() {
                return;
            }
            if job.state.finished() {
                admitted = queue.admit((job.camera, job.start, job.end), by);
                if admitted.is_err() {
                    return;
                }
                job.by = by.to_string();
            }
            if job.state == State::Saved || job.error == Some(Problem::TooMuch) {
                job.start_over(now);
            }
            job.due = None;
            job.attempts = 0;
            job.failing_since = None;
            if let Some((why, until)) = &mut queue.pause {
                // It would only fail again, but whatever stops it can be looked at now.
                *until = Instant::now();
                job.state = State::Paused;
                job.error = Some(*why);
            } else {
                job.state = State::Queued;
                job.error = None;
            }
        });
        admitted.and(job.ok_or(Refusal::NotFound))
    }

    fn cancel(&self, id: &str) -> Option<Job> {
        self.change(id, |job, queue| {
            if job.state.finished() {
                return;
            }
            // The job must not change state again, so it is no longer being worked on.
            if let Some((_, stop)) = queue.working.take_if(|w| w.0 == job.id) {
                stop.notify_one();
            }
            // Its upload may have been complete without this end knowing.
            if job.state != State::Uploading {
                job.error = None;
            } else {
                job.error = Some(Problem::Unknown);
            }
            job.state = State::Cancelled;
            job.due = None;
        })
    }

    fn view(self: &Arc<Self>) -> SavesReply {
        let mut queue = self.lock();
        let trusted = match queue.proton {
            Proton::Connected => PROTON_AGE,
            _ => TROUBLE_AGE,
        };
        let old = queue.proton_at.is_none_or(|at| at.elapsed() > trusted);
        if self.courier.is_some() && old && !queue.asking && queue.working.is_none() {
            queue.asking = true;
            tokio::spawn(self.clone().ask_proton());
        }
        let now = (self.clock)();
        SavesReply {
            proton: queue.proton,
            saves: queue.jobs.iter().map(|j| j.view(now, &queue)).collect(),
        }
    }

    /// For the Admin view. Asks nobody.
    pub fn health(&self) -> health::Saves {
        let now = (self.clock)();
        let queue = self.lock();
        let ago = |t: u64| now.saturating_sub(t);
        let open = || queue.jobs.iter().filter(|j| !j.state.finished());
        let saved = queue.jobs.iter().filter(|j| j.state == State::Saved);
        health::Saves {
            proton: queue.proton,
            waiting: open().count(),
            needs_attention: open()
                .filter(|j| j.failing_since.is_some_and(|t| ago(t) >= ATTENTION))
                .count(),
            oldest_ago: open().map(|j| ago(j.created)).max(),
            last_saved_ago: saved.map(|j| ago(j.updated)).min(),
        }
    }

    // ---- The worker

    /// Works on the queue for as long as the program runs.
    pub async fn run(self: Arc<Self>) {
        let Some(courier) = &self.courier else { return };
        loop {
            let changed = self.changed.notified();
            match self.next() {
                Step::Work(job, stop) => self.work(&**courier, *job, &stop).await,
                Step::AskProton => self.clone().ask_proton().await,
                Step::WaitUntil(Some(at)) => tokio::select! {
                    () = sleep_until(at) => {}
                    () = changed => {}
                },
                Step::WaitUntil(None) => changed.await,
            }
        }
    }

    fn next(&self) -> Step {
        let now = Instant::now();
        let mut queue = self.lock();
        if let Some((why, until)) = queue.pause {
            if !queue.jobs.iter().any(|j| !j.state.finished()) {
                queue.pause = None;
            } else if until > now {
                return Step::WaitUntil(Some(until));
            } else if why == Problem::SignedOut {
                return Step::AskProton;
            } else {
                self.resume(&mut queue);
            }
        }
        let waiting = |j: &&Job| matches!(j.state, State::Queued | State::Retrying);
        let ready = |j: &&Job| j.due.is_none_or(|due| due <= now);
        let next = queue.jobs.iter().filter(waiting).find(ready).cloned();
        if let Some(job) = next {
            let stop = Arc::new(Notify::new());
            queue.working = Some((job.id.clone(), stop.clone()));
            return Step::Work(Box::new(job), stop);
        }
        let due = queue.jobs.iter().filter(waiting).filter_map(|j| j.due);
        Step::WaitUntil(due.min())
    }

    async fn work(&self, courier: &dyn Courier, job: Job, stop: &Notify) {
        let id = job.id.clone();
        let report = |news: Report| self.note(&id, news);
        let delivery = AssertUnwindSafe(courier.deliver(job, &report)).catch_unwind();
        let result = tokio::select! {
            result = delivery => result.unwrap_or(Err(Problem::Unknown)),
            // `cancel` has already said so in the job.
            () = stop.notified() => return,
        };
        self.finish(&id, result);
    }

    /// Whether this job is still being worked on. If not, it was cancelled a moment ago.
    fn is_working(queue: &Queue, id: &str) -> bool {
        queue.working.as_ref().is_some_and(|w| w.0 == id)
    }

    fn note(&self, id: &str, news: Report) {
        self.change(id, |job, queue| {
            if !Self::is_working(queue, id) {
                return;
            }
            match news {
                Report::Fetching => job.state = State::Fetching,
                Report::Uploading => job.state = State::Uploading,
                Report::Sent {
                    file,
                    reached,
                    missing,
                } => {
                    job.missing += missing;
                    job.files.push(file);
                    job.reached = Some(reached);
                    // That is progress, so the waiting starts from the beginning.
                    job.attempts = 0;
                    job.failing_since = None;
                    job.error = None;
                }
                Report::Growing(end) => job.seen_end = Some(end),
                Report::Longer(end) => job.end = end,
                Report::Break(at) => job.breaks.push(at),
            }
        });
    }

    fn finish(&self, id: &str, result: Result<(), Problem>) {
        let now = (self.clock)();
        self.change(id, |job, queue| {
            if !Self::is_working(queue, id) {
                return;
            }
            queue.working = None;
            let seen = match result {
                Ok(()) => Some(Proton::Connected),
                Err(Problem::SignedOut) => Some(Proton::SignedOut),
                Err(Problem::Uploader) => Some(Proton::Unreachable),
                Err(_) => None,
            };
            if let Some(proton) = seen {
                queue.proton = proton;
                queue.proton_at = Some(Instant::now());
            }
            job.error = result.err();
            let Err(problem) = result else {
                job.state = State::Saved;
                job.attempts = 0;
                job.failing_since = None;
                eprintln!("save {id}: saved");
                return;
            };
            if problem != Problem::Growing {
                job.failing_since.get_or_insert(now);
            }
            match problem.response() {
                Policy::Wait => {
                    job.state = State::Queued;
                    job.due = Some(Instant::now() + GROWING);
                }
                Policy::GiveUp => job.state = State::Failed,
                Policy::Pause => {
                    let again = if problem == Problem::Full {
                        FULL
                    } else {
                        SIGNED_OUT
                    };
                    queue.pause = Some((problem, Instant::now() + again));
                    job.state = State::Paused;
                    for other in queue.jobs.iter_mut().filter(|j| !j.state.finished()) {
                        other.state = State::Paused;
                        other.error = Some(problem);
                        other.due = None;
                    }
                }
                Policy::Retry => {
                    if problem == Problem::Mismatch {
                        job.mismatches += 1;
                    }
                    job.attempts = job.attempts.saturating_add(1);
                    job.state = State::Retrying;
                    job.due = Some(Instant::now() + queue.jitter.wait(job.attempts));
                }
            }
            eprintln!("save {id}: {problem:?}, attempt {}", job.attempts);
        });
    }

    /// Lets the jobs go on after a pause.
    fn resume(&self, queue: &mut Queue) {
        queue.pause = None;
        for job in queue.jobs.iter_mut().filter(|j| j.state == State::Paused) {
            job.state = State::Queued;
            job.error = None;
        }
        self.store(queue);
    }

    async fn ask_proton(self: Arc<Self>) {
        let Some(courier) = &self.courier else { return };
        let proton = courier.proton().await;
        let mut queue = self.lock();
        queue.asking = false;
        queue.proton = proton;
        queue.proton_at = Some(Instant::now());
        if let Some((Problem::SignedOut, until)) = &mut queue.pause {
            if proton == Proton::Connected {
                self.resume(&mut queue);
            } else {
                *until = Instant::now() + SIGNED_OUT;
            }
        }
    }
}

// ---- The API

#[derive(Serialize)]
struct SavesReply {
    proton: Proton,
    saves: Vec<JobReply>,
}

#[derive(Serialize)]
struct JobReply {
    id: String,
    camera: u32,
    start: String,
    end: String,
    state: State,
    error: Option<Problem>,
    /// Seconds until it is tried again.
    retry_in: Option<u64>,
    needs_attention: bool,
    created: u64,
    updated: u64,
    /// The files that Proton has.
    files: Vec<String>,
    /// Seconds of video that the DVR does not have, and so neither do the files.
    missing: u64,
}

impl Job {
    fn view(&self, now: u64, queue: &Queue) -> JobReply {
        let until = match self.state {
            State::Paused => queue.pause.map(|p| p.1),
            _ => self.due,
        };
        let until = until.filter(|_| !self.state.finished() && !self.state.active());
        let left = until.map(|t| t.saturating_duration_since(Instant::now()).as_secs());
        let failing = self.failing_since.filter(|_| !self.state.finished());
        JobReply {
            id: self.id.clone(),
            camera: self.camera,
            start: format_time(self.start),
            end: format_time(self.end),
            state: self.state,
            error: self.error,
            retry_in: left,
            needs_attention: failing.is_some_and(|t| now.saturating_sub(t) >= ATTENTION),
            created: self.created,
            updated: self.updated,
            files: self.files.clone(),
            missing: (self.missing + 500) / 1000,
        }
    }
}

/// Why a save was not accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refusal {
    BadRequest,
    NotSetUp,
    /// The DVR lists no recording that holds the whole range.
    NotListed,
    QueueFull,
    /// A longer save that holds this one has not been done yet.
    AlreadyWaiting,
    NotFound,
    Dvr(&'static str),
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let (status, error) = match self {
            Refusal::BadRequest => (StatusCode::BAD_REQUEST, "bad_request"),
            Refusal::NotSetUp => (StatusCode::SERVICE_UNAVAILABLE, "not_set_up"),
            Refusal::NotListed => (StatusCode::CONFLICT, "not_listed"),
            Refusal::QueueFull => (StatusCode::TOO_MANY_REQUESTS, "queue_full"),
            Refusal::AlreadyWaiting => (StatusCode::CONFLICT, "already_waiting"),
            Refusal::NotFound => return StatusCode::NOT_FOUND.into_response(),
            Refusal::Dvr(code) => (StatusCode::BAD_GATEWAY, code),
        };
        (status, Json(json!({ "error": error }))).into_response()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewSave {
    camera: u32,
    start: String,
    end: String,
}

pub async fn list_handler(AxumState(state): AxumState<AppState>) -> Response {
    Json(state.saves.view()).into_response()
}

pub async fn add_handler(
    AxumState(state): AxumState<AppState>,
    headers: HeaderMap,
    body: Result<Json<NewSave>, JsonRejection>,
) -> Response {
    let by = auth::device_id(&headers);
    match add(&state, body.ok().map(|Json(new)| new), &by).await {
        Ok(job) => reply(&state, job).await,
        Err(refusal) => refusal.into_response(),
    }
}

async fn add(state: &AppState, new: Option<NewSave>, by: &str) -> Result<Job, Refusal> {
    let new = new.ok_or(Refusal::BadRequest)?;
    let range = parse_time(&new.start).zip(parse_time(&new.end));
    let (start, end) = range
        .filter(|(start, end)| start < end && *end - *start <= MAX_LENGTH)
        .ok_or(Refusal::BadRequest)?;
    if !state.cfg.cameras.contains(&new.camera) {
        return Err(Refusal::BadRequest);
    }
    if state.saves.courier.is_none() {
        return Err(Refusal::NotSetUp);
    }
    let day = state.recordings.day(new.camera, start.date()).await;
    let day = day.map_err(|e| Refusal::Dvr(e.code()))?;
    let mut holding = day.iter().filter(|r| r.start <= start && end <= r.end);
    let recording = holding.next().ok_or(Refusal::NotListed)?;
    let whole = (recording.start, recording.end) == (start, end);
    let name = state.names.get(new.camera);
    let range = (start, end);
    state.saves.add(new.camera, &name, range, whole, by)
}

/// Answers with a job, once it is safely on disk.
async fn reply(state: &AppState, job: Job) -> Response {
    if !state.saves.writer.saved().await {
        return not_saved();
    }
    let queue = state.saves.lock();
    Json(job.view((state.saves.clock)(), &queue)).into_response()
}

pub async fn retry_handler(
    AxumState(state): AxumState<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    match state.saves.retry(&id, &auth::device_id(&headers)) {
        Ok(job) => reply(&state, job).await,
        Err(refusal) => refusal.into_response(),
    }
}

pub async fn cancel_handler(
    AxumState(state): AxumState<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.saves.cancel(&id) {
        Some(job) => reply(&state, job).await,
        None => Refusal::NotFound.into_response(),
    }
}

#[cfg(test)]
mod queue_tests;
#[cfg(test)]
mod tests;
