//! Which days have recordings, and what they are. Search results are kept in memory
//! only, because the DVR answers slowly and a month takes about 90 searches.
//!
//! A day is reported as empty only while a recent answer from the DVR says so.
//! Whatever is not known, for any reason, is `unknown`.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use time::{Date, OffsetDateTime};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::dvr::clock::{format_date, format_month, format_time, parse_date, parse_month};
use crate::dvr::{Channel, Dvr, DvrError, Recording};
use crate::AppState;

/// How long an answer about today is trusted, and one about any other day.
const TODAY_AGE: Duration = Duration::from_secs(30);
const OTHER_AGE: Duration = Duration::from_secs(6 * 3600);
/// A search that failed is not repeated sooner than this.
const RETRY_AGE: Duration = Duration::from_secs(10);
/// Bounds on the cache: days of one camera, and recordings in all of them.
const MAX_DAYS: usize = 2000;
const MAX_RECORDINGS: usize = 200_000;
/// Months waiting to be loaded. The ones asked for longest ago are dropped.
const MAX_MONTHS: usize = 6;
/// Failures in a row after which loading a month is given up for now.
const MAX_FAILURES: u32 = 3;
/// Must be shorter than the server's limit for a whole request.
const LIST_WAIT: Duration = Duration::from_secs(15);

/// A camera number and a day.
type Key = (u32, Date);
type Found = Result<Arc<Vec<Recording>>, DvrError>;

pub struct Recordings {
    pub dvr: Arc<Dvr>,
    cameras: Vec<u32>,
    cache: Mutex<Cache>,
    /// Playbacks that have no video yet.
    starting: watch::Sender<usize>,
}

/// Exists while a playback is starting.
pub struct Starting(Arc<Recordings>);

impl Drop for Starting {
    fn drop(&mut self) {
        self.0.starting.send_modify(|n| *n -= 1);
    }
}

#[derive(Default)]
struct Cache {
    days: HashMap<Key, Entry>,
    /// Months being loaded, the most urgent first, and what is left of each.
    months: VecDeque<(Date, VecDeque<Key>)>,
    loading: bool,
    warmed: bool,
    /// Why loading was last given up.
    trouble: Option<(DvrError, Instant)>,
}

enum Entry {
    Searching(watch::Receiver<Option<Found>>),
    Done {
        found: Found,
        at: Instant,
        when: When,
    },
}

/// A day relative to now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum When {
    Past,
    /// It may be this day where the DVR is.
    Today,
    Future,
}

/// The DVR does not say its time zone, so every date that it is somewhere on Earth
/// counts as today.
fn when(day: Date, now: OffsetDateTime) -> When {
    if day < (now - time::Duration::hours(12)).date() {
        When::Past
    } else if day > (now + time::Duration::hours(14)).date() {
        When::Future
    } else {
        When::Today
    }
}

impl Entry {
    /// The answer, if there is one and it is still to be believed.
    fn current(&self, now: When) -> Option<&Found> {
        let Entry::Done { found, at, when } = self else {
            return None;
        };
        let age = match (found, when) {
            (Err(_), _) => RETRY_AGE,
            (Ok(_), When::Today) => TODAY_AGE,
            // An empty day in the future says nothing once the day has come.
            (Ok(_), When::Future) if now != When::Future => return None,
            (Ok(_), _) => OTHER_AGE,
        };
        (at.elapsed() < age).then_some(found)
    }
}

impl Cache {
    fn current(&self, key: Key) -> Option<&Found> {
        let now = when(key.1, OffsetDateTime::now_utc());
        self.days.get(&key)?.current(now)
    }

    /// Makes room by dropping the oldest answers.
    fn trim(&mut self) {
        let size = |e: &Entry| match e {
            Entry::Done { found: Ok(l), .. } => l.len(),
            _ => 0,
        };
        let mut total: usize = self.days.values().map(size).sum();
        while self.days.len() > MAX_DAYS || total > MAX_RECORDINGS {
            let oldest = self
                .days
                .iter()
                .filter_map(|(key, e)| match e {
                    Entry::Done { at, .. } => Some((*at, *key)),
                    Entry::Searching(_) => None,
                })
                .min();
            let Some((_, key)) = oldest else { return };
            total -= self.days.remove(&key).as_ref().map_or(0, size);
        }
    }

    /// Puts a month at the front of the queue, or at the back if it is only a guess
    /// at what will be wanted. Returns whether anything is left to search.
    fn want(&mut self, month: Date, cameras: &[u32], urgent: bool) -> bool {
        let job = match self.months.iter().position(|(m, _)| *m == month) {
            Some(at) if urgent => self.months.remove(at),
            Some(_) => return true,
            None => {
                let missing: VecDeque<Key> = search_order(month, cameras)
                    .filter(|key| self.current(*key).is_none())
                    .collect();
                (!missing.is_empty()).then_some((month, missing))
            }
        };
        let Some(job) = job else { return false };
        if urgent {
            self.months.push_front(job);
            self.months.truncate(MAX_MONTHS);
        } else if self.months.len() < MAX_MONTHS {
            self.months.push_back(job);
        }
        true
    }

    /// The next search to make for the months wanted.
    fn next_wanted(&mut self) -> Option<Key> {
        while let Some((_, missing)) = self.months.front_mut() {
            let Some(key) = missing.pop_front() else {
                self.months.pop_front();
                continue;
            };
            if self.current(key).is_none() {
                return Some(key);
            }
        }
        None
    }
}

fn days_of(month: Date) -> impl DoubleEndedIterator<Item = Date> {
    let last = month.month().length(month.year());
    (1..=last).filter_map(move |d| month.replace_day(d).ok())
}

/// Newest day first, since recent recordings are wanted most. Days to come are last.
fn search_order(month: Date, cameras: &[u32]) -> impl Iterator<Item = Key> + '_ {
    let now = OffsetDateTime::now_utc();
    let (future, rest): (Vec<_>, Vec<_>) =
        days_of(month).partition(|d| when(*d, now) == When::Future);
    let days = rest.into_iter().rev().chain(future);
    days.flat_map(move |day| cameras.iter().map(move |&cam| (cam, day)))
}

impl Recordings {
    pub fn new(dvr: Arc<Dvr>, cameras: &[u32]) -> Arc<Self> {
        Arc::new(Recordings {
            dvr,
            cameras: cameras.to_vec(),
            cache: Mutex::default(),
            starting: watch::Sender::new(0),
        })
    }

    /// Holds back the loading of months, which slows the DVR down, until the result
    /// is dropped. Someone is waiting for a playback, and nobody for a whole month.
    pub fn playback_starting(self: &Arc<Self>) -> Starting {
        self.starting.send_modify(|n| *n += 1);
        Starting(self.clone())
    }

    /// One camera's recordings on one day. Everyone asking at once shares a search.
    pub async fn day(self: &Arc<Self>, camera: u32, day: Date) -> Found {
        let key = (camera, day);
        let mut answer = {
            let mut cache = self.cache.lock().unwrap();
            if let Some(found) = cache.current(key) {
                return found.clone();
            }
            match cache.days.get(&key) {
                Some(Entry::Searching(answer)) => answer.clone(),
                _ => {
                    let (tx, rx) = watch::channel(None);
                    cache.days.insert(key, Entry::Searching(rx.clone()));
                    // In its own task, so that the answer is kept even if whoever
                    // asked for it leaves.
                    tokio::spawn(self.clone().search(key, tx));
                    rx
                }
            }
        };
        let found = answer.wait_for(Option::is_some).await;
        found
            .ok()
            .and_then(|f| f.clone())
            .unwrap_or(Err(DvrError::Lost))
    }

    async fn search(self: Arc<Self>, key: Key, answer: watch::Sender<Option<Found>>) {
        let (camera, day) = key;
        // Judged before asking, in case midnight passes meanwhile.
        let when = when(day, OffsetDateTime::now_utc());
        let found = match Channel::of_camera(camera) {
            Some(channel) => self.dvr.search(channel, day).await.map(Arc::new),
            None => Err(DvrError::Garbled("the DVR has no camera 0")),
        };
        if let Err(e) = &found {
            eprintln!("recordings: search of camera {camera} failed: {e}");
        }
        let mut cache = self.cache.lock().unwrap();
        let done = Entry::Done {
            found: found.clone(),
            at: Instant::now(),
            when,
        };
        cache.days.insert(key, done);
        cache.trim();
        answer.send_replace(Some(found));
    }

    /// Loads the months wanted, one search at a time so that a viewer's own request
    /// never has to wait for more than one of them.
    async fn load_months(self: Arc<Self>) {
        let mut failures = 0;
        let mut starting = self.starting.subscribe();
        loop {
            let _ = starting.wait_for(|n| *n == 0).await;
            let next = {
                let mut cache = self.cache.lock().unwrap();
                let next = cache.next_wanted();
                cache.loading = next.is_some();
                next
            };
            let Some((camera, day)) = next else { return };
            let error = self.day(camera, day).await.err();
            failures = if error.is_some() { failures + 1 } else { 0 };
            let hopeless = |e: &DvrError| e.affects_all() || failures >= MAX_FAILURES;
            if let Some(e) = error.filter(hopeless) {
                let mut cache = self.cache.lock().unwrap();
                cache.months.clear();
                cache.loading = false;
                cache.trouble = Some((e, Instant::now()));
                return;
            }
        }
    }

    /// What is known about a month now. Starts loading the rest.
    fn month(self: &Arc<Self>, month: Date) -> MonthReply {
        let mut cache = self.cache.lock().unwrap();
        let trouble = cache
            .trouble
            .filter(|(_, at)| at.elapsed() < RETRY_AGE)
            .map(|(e, _)| e);
        let pending = trouble.is_none() && cache.want(month, &self.cameras, true);
        if !cache.warmed {
            cache.warmed = true;
            let this = OffsetDateTime::now_utc().date().replace_day(1);
            let this = this.unwrap_or(month);
            let last = this.previous_day().and_then(|d| d.replace_day(1).ok());
            for guess in [Some(this), last].into_iter().flatten() {
                cache.want(guess, &self.cameras, false);
            }
        }
        if trouble.is_none() && !cache.loading && !cache.months.is_empty() {
            cache.loading = true;
            tokio::spawn(self.clone().load_months());
        }

        let mut error = trouble;
        let mut days = Vec::new();
        for day in days_of(month) {
            let mut cameras = BTreeMap::new();
            for &cam in &self.cameras {
                let state = match cache.current((cam, day)) {
                    Some(Ok(list)) if list.is_empty() => "no",
                    Some(Ok(_)) => "yes",
                    Some(Err(e)) => {
                        error = error.or(Some(*e));
                        "unknown"
                    }
                    None => "unknown",
                };
                cameras.insert(cam, state);
            }
            days.push(DayReply {
                date: format_date(day),
                cameras,
            });
        }
        MonthReply {
            month: format_month(month),
            days,
            pending,
            error: error.map(DvrError::code),
        }
    }
}

#[derive(Serialize)]
struct MonthReply {
    month: String,
    days: Vec<DayReply>,
    /// Searches are still running, so ask again shortly.
    pending: bool,
    error: Option<&'static str>,
}

#[derive(Serialize)]
struct DayReply {
    date: String,
    cameras: BTreeMap<u32, &'static str>,
}

#[derive(Serialize)]
struct ListReply {
    date: String,
    cameras: Vec<CameraReply>,
}

#[derive(Serialize)]
struct CameraReply {
    id: u32,
    /// `None` if the DVR did not answer, which is not the same as an empty list.
    recordings: Option<Vec<RecordingReply>>,
    error: Option<&'static str>,
}

#[derive(Serialize)]
struct RecordingReply {
    start: String,
    end: String,
    size: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MonthQuery {
    month: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DateQuery {
    date: String,
}

pub async fn days_handler(
    State(state): State<AppState>,
    query: Result<Query<MonthQuery>, QueryRejection>,
) -> Response {
    match query.ok().and_then(|q| parse_month(&q.month)) {
        Some(month) => Json(state.recordings.month(month)).into_response(),
        None => StatusCode::BAD_REQUEST.into_response(),
    }
}

pub async fn list_handler(
    State(state): State<AppState>,
    query: Result<Query<DateQuery>, QueryRejection>,
) -> Response {
    let Some(day) = query.ok().and_then(|q| parse_date(&q.date)) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let recordings = &state.recordings;
    let cameras = recordings.cameras.iter().map(|&id| async move {
        let found = tokio::time::timeout(LIST_WAIT, recordings.day(id, day)).await;
        let found = found.unwrap_or(Err(DvrError::Lost));
        let reply = |r: &Recording| RecordingReply {
            start: format_time(r.start),
            end: format_time(r.end),
            size: r.size,
        };
        CameraReply {
            id,
            error: found.as_ref().err().map(|e| e.code()),
            recordings: found.ok().map(|list| list.iter().map(reply).collect()),
        }
    });
    Json(ListReply {
        date: format_date(day),
        cameras: join_all(cameras).await,
    })
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dvr::fake::{at, quick, Fake, Search};
    use crate::dvr::Timing;

    const SEARCH: u16 = 0x6F;

    fn date(text: &str) -> Date {
        parse_date(text).unwrap()
    }

    fn utc(text: &str) -> OffsetDateTime {
        at(text).assume_utc()
    }

    fn done(found: Found, when: When) -> Entry {
        Entry::Done {
            found,
            at: Instant::now(),
            when,
        }
    }

    #[test]
    fn today_is_any_date_it_is_somewhere() {
        let now = utc("2026-12-10T15:00:00");
        assert_eq!(when(date("2026-12-09"), now), When::Past);
        assert_eq!(when(date("2026-12-10"), now), When::Today);
        assert_eq!(when(date("2026-12-11"), now), When::Today);
        assert_eq!(when(date("2026-12-12"), now), When::Future);
        let morning = utc("2026-12-10T05:00:00");
        assert_eq!(when(date("2026-12-09"), morning), When::Today);
        assert_eq!(when(date("2026-12-11"), morning), When::Future);
    }

    #[tokio::test(start_paused = true)]
    async fn answers_are_believed_only_for_a_while() {
        let empty = || Ok(Arc::new(vec![]));
        let past = done(empty(), When::Past);
        let today = done(empty(), When::Today);
        let future = done(empty(), When::Future);
        let failed = done(Err(DvrError::Lost), When::Past);
        assert!(future.current(When::Future).is_some());
        assert!(future.current(When::Today).is_none(), "the day has come");

        tokio::time::advance(RETRY_AGE).await;
        assert!(failed.current(When::Past).is_none());
        assert!(today.current(When::Today).is_some());
        tokio::time::advance(TODAY_AGE).await;
        assert!(today.current(When::Today).is_none());
        // Searched while it was still going on, so the end of it may be missing.
        assert!(today.current(When::Past).is_none());
        assert!(past.current(When::Past).is_some());
        tokio::time::advance(OTHER_AGE).await;
        assert!(past.current(When::Past).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn the_cache_is_bounded_and_drops_the_oldest() {
        let mut cache = Cache::default();
        let long = vec![
            Recording {
                start: at("2026-12-10T08:00:00"),
                end: at("2026-12-10T08:00:01"),
                size: 1
            };
            MAX_RECORDINGS / 4
        ];
        let long = Arc::new(long);
        let mut day = date("2020-01-01");
        for _ in 0..6 {
            cache
                .days
                .insert((1, day), done(Ok(long.clone()), When::Past));
            tokio::time::advance(Duration::from_secs(1)).await;
            day = day.next_day().unwrap();
        }
        cache.trim();
        assert_eq!(cache.days.len(), 4);
        assert!(!cache.days.contains_key(&(1, date("2020-01-02"))));
        assert!(cache.days.contains_key(&(1, date("2020-01-03"))));

        for _ in 0..MAX_DAYS + 50 {
            cache
                .days
                .insert((1, day), done(Ok(Arc::default()), When::Past));
            day = day.next_day().unwrap();
        }
        cache.trim();
        assert_eq!(cache.days.len(), MAX_DAYS);
    }

    async fn loaded(recordings: &Arc<Recordings>, month: &str) -> MonthReply {
        for _ in 0..1000 {
            let reply = recordings.month(parse_month(month).unwrap());
            if !reply.pending {
                return reply;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the month never finished loading");
    }

    fn states(reply: &MonthReply, camera: u32, state: &str) -> Vec<String> {
        let days = reply.days.iter();
        days.filter(|d| d.cameras[&camera] == state)
            .map(|d| d.date.clone())
            .collect()
    }

    #[tokio::test]
    async fn a_month_loads_in_the_background() {
        let fake = Fake::start().await;
        let recordings = Recordings::new(fake.client(quick()), &[1, 2]);
        let first = recordings.month(parse_month("2026-12").unwrap());
        assert!(first.pending);
        assert_eq!(first.days.len(), 31);
        assert_eq!(
            states(&first, 1, "unknown").len(),
            31,
            "nothing is known yet"
        );

        let reply = loaded(&recordings, "2026-12").await;
        assert_eq!(reply.error, None);
        for camera in [1, 2] {
            assert_eq!(states(&reply, camera, "yes"), ["2026-12-10"]);
            assert_eq!(states(&reply, camera, "no").len(), 30);
        }
        assert_eq!(loaded(&recordings, "2028-02").await.days.len(), 29);
    }

    #[tokio::test]
    async fn failed_searches_are_unknown_never_no() {
        let fake = Fake::start().await;
        for mode in [
            Search::Refuse(50),
            Search::Silent,
            Search::Garbage,
            Search::Drop,
            Search::Oversized,
        ] {
            fake.set(|s| s.search = mode);
            let timing = Timing {
                search: Duration::from_millis(50),
                login_spacing: Duration::from_millis(5),
                ..quick()
            };
            let recordings = Recordings::new(fake.client(timing), &[3]);
            let reply = loaded(&recordings, "2026-12").await;
            assert_eq!(states(&reply, 3, "unknown").len(), 31, "{mode:?}");
            assert!(reply.error.is_some(), "{mode:?}");
        }
    }

    #[tokio::test]
    async fn months_wait_while_a_playback_starts() {
        let fake = Fake::start().await;
        let recordings = Recordings::new(fake.client(quick()), &[1]);
        let starting = recordings.playback_starting();
        assert!(recordings.month(parse_month("2026-12").unwrap()).pending);
        // A day that someone asks for is still searched.
        let day = recordings.day(1, date("2026-12-10")).await;
        assert_eq!(day.unwrap().len(), 2);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(fake.count(SEARCH), 1);
        drop(starting);
        assert_eq!(loaded(&recordings, "2026-12").await.error, None);
    }

    #[tokio::test]
    async fn a_refused_login_ends_the_loading_at_once() {
        let fake = Fake::start().await;
        fake.set(|s| s.login_ack = 12);
        let recordings = Recordings::new(fake.client(quick()), &[1]);
        let reply = loaded(&recordings, "2026-12").await;
        assert_eq!(reply.error, Some("login_refused"));
        assert_eq!(states(&reply, 1, "unknown").len(), 31);
        for _ in 0..20 {
            recordings.month(parse_month("2026-11").unwrap());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(fake.count(0x1F), 1);
    }

    #[tokio::test]
    async fn identical_searches_are_made_once() {
        let fake = Fake::start().await;
        fake.set(|s| s.search = Search::Slow(Duration::from_millis(50)));
        let recordings = Recordings::new(fake.client(quick()), &[1]);
        let day = date("2026-12-10");
        let asks = (0..20).map(|_| recordings.day(1, day));
        for found in join_all(asks).await {
            assert_eq!(found.unwrap().len(), 2);
        }
        recordings.day(1, day).await.unwrap();
        assert_eq!(fake.count(SEARCH), 1);

        // Leaving does not waste a search that has begun.
        let other = date("2026-12-11");
        let left = tokio::time::timeout(Duration::from_millis(5), recordings.day(1, other));
        assert!(left.await.is_err());
        recordings.day(1, other).await.unwrap();
        assert_eq!(fake.count(SEARCH), 2);
    }

    #[test]
    fn the_month_being_looked_at_comes_first() {
        let mut cache = Cache::default();
        let month = |text| parse_month(text).unwrap();
        assert!(cache.want(month("2020-01"), &[1], true));
        assert!(cache.want(month("2020-02"), &[1], false));
        assert!(cache.want(month("2020-03"), &[1], true));
        assert_eq!(cache.next_wanted(), Some((1, date("2020-03-31"))));
        assert!(cache.want(month("2020-02"), &[1], true));
        assert_eq!(cache.next_wanted(), Some((1, date("2020-02-29"))));
        assert_eq!(cache.next_wanted(), Some((1, date("2020-02-28"))));
        for year in 2001..2019 {
            let january = format!("{year}-01");
            cache.want(parse_month(&january).unwrap(), &[1], true);
        }
        assert_eq!(cache.months.len(), MAX_MONTHS);
    }
}
