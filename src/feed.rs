//! One ffmpeg per camera and quality, shared by everyone watching it.
//!
//! ffmpeg's fragmented MP4 is split into the initialization segment and media
//! fragments. The feed keeps the initialization segment and the fragments since
//! the last keyframe, so a viewer who joins a running feed starts playing at once.
//! After the last viewer leaves, ffmpeg keeps running briefly so that switching
//! back to a camera, or reconnecting, is instant too.

use std::collections::{HashMap, VecDeque};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use tokio::io::AsyncReadExt;
use tokio::process::Child;
use tokio::sync::{broadcast, Notify};
use tokio::task::JoinHandle;

use crate::config::{Config, Quality};
use crate::ffmpeg::ffmpeg;
use crate::health::Running;
use crate::mp4::{Segment, Splitter};
use crate::stream::{log_stderr, loggable, rtsp_url, FAST_PROBE, RTSP_INPUT};

/// How long ffmpeg keeps running after the last viewer leaves.
pub const LINGER: Duration = Duration::from_secs(20);
/// Fragments a viewer may fall behind before it skips to the next keyframe
/// (about 13 s of video at five fragments a second).
const CHANNEL_CAPACITY: usize = 64;
/// A keyframe interval larger than this is not kept for late joiners.
const MAX_GOP_BYTES: usize = 8 << 20;
/// Total size of the fragments the channel may hold. About twice what 13 s of
/// 20 Mbit/s video needs; a stream beyond it is stopped.
const MAX_QUEUED_BYTES: usize = 64 << 20;
/// Viewers of one camera at one quality.
const MAX_VIEWERS: usize = 10;
/// Of those, the most on one device, so that a lost phone cannot keep the others from
/// watching. More than one, for a second tab and for a connection that has yet to end.
const MAX_FROM_ONE: usize = 3;
/// ffmpeg exits by itself when the DVR stalls; this is a backstop.
const READ_TIMEOUT: Duration = Duration::from_secs(20);
/// Matches the Linux pipe buffer, so one read usually drains it.
const CHUNK_SIZE: usize = 64 * 1024;

/// The rates shown are averages over this long.
const RATE_OVER: Duration = Duration::from_secs(10);

type Key = (u32, Quality);

#[derive(Clone)]
pub struct Chunk {
    pub bytes: Bytes,
    /// The chunk is a place a new or lagging viewer can start from.
    pub key: bool,
}

/// Where ffmpeg reads a camera from, as its arguments up to and including `-i`.
type Input = Box<dyn Fn(&Config, u32, Quality) -> Vec<String> + Send + Sync>;

pub struct Feeds {
    cfg: Arc<Config>,
    input: Input,
    live: Mutex<HashMap<Key, Arc<Feed>>>,
    /// How each camera did last, kept after its feed has stopped.
    past: Mutex<HashMap<u32, Past>>,
}

/// What is remembered of a camera's last stream.
#[derive(Clone, Default)]
pub struct Past {
    /// When its last video arrived.
    pub video: Option<Instant>,
    /// Why it last stopped by itself, if nothing has worked since.
    pub trouble: Option<(Instant, String)>,
}

/// A running stream, for the Admin view.
pub struct Stream {
    pub quality: Quality,
    pub viewers: usize,
    pub running: Duration,
    /// Since its last video arrived; `None` before the first.
    pub quiet: Option<Duration>,
    /// Pictures and bits a second, over the last few seconds.
    pub rate: Option<(f64, f64)>,
}

pub struct Feed {
    started: Instant,
    state: Mutex<FeedState>,
    stop: Notify,
    /// Set when a person asked for the stream to be started anew.
    restart: AtomicBool,
}

#[derive(Default)]
struct FeedState {
    /// `None` once ffmpeg has stopped; receivers then see the channel close.
    tx: Option<broadcast::Sender<Chunk>>,
    init: Option<Bytes>,
    gop: Vec<Bytes>,
    gop_bytes: usize,
    gop_valid: bool,
    /// Sizes of the fragments the channel can still hold, oldest first.
    queued: VecDeque<usize>,
    queued_bytes: usize,
    /// How many there are on each device, by its public id.
    viewers: HashMap<String, usize>,
    /// Changes whenever a viewer joins or the last one leaves, so a pending
    /// linger timeout can tell it is out of date.
    idle_generation: u64,
    /// Arrival, size and number of pictures of recent fragments.
    recent: VecDeque<(Instant, usize, u32)>,
}

/// A viewer's place in a feed. Dropping it leaves the feed.
pub struct Subscription {
    /// Initialization segment and fragments since the last keyframe, to send first.
    pub backlog: Vec<Bytes>,
    /// Whether the backlog starts at a keyframe; if not, wait for one.
    pub has_keyframe: bool,
    pub rx: broadcast::Receiver<Chunk>,
    /// The feed was already running when this viewer joined.
    pub shared: bool,
    feed: Arc<Feed>,
    device: String,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.feed.leave(&self.device);
    }
}

impl Feeds {
    pub fn new(cfg: Arc<Config>) -> Arc<Self> {
        Self::with_input(cfg, Box::new(rtsp_input))
    }

    /// Reads cameras from somewhere other than the DVR, for tests.
    pub fn with_input(cfg: Arc<Config>, input: Input) -> Arc<Self> {
        Arc::new(Feeds {
            cfg,
            input,
            live: Mutex::new(HashMap::new()),
            past: Mutex::default(),
        })
    }

    /// Joins the running feed for this camera and quality, starting one if needed.
    /// Returns `None` if it already has as many viewers as allowed, in all or on `device`.
    pub fn join(
        self: &Arc<Self>,
        cam: u32,
        quality: Quality,
        device: &str,
    ) -> Option<Subscription> {
        let key = (cam, quality);
        let mut live = self.live.lock().unwrap();
        if let Some(feed) = live.get(&key) {
            if feed.state.lock().unwrap().is_full_for(device) {
                return None;
            }
            if let Some(sub) = Feed::subscribe(feed, true, device) {
                return Some(sub);
            }
        }
        let (tx, _) = broadcast::channel(CHANNEL_CAPACITY);
        let feed = Arc::new(Feed::new(tx));
        let sub = Feed::subscribe(&feed, false, device).expect("a new feed is open");
        live.insert(key, feed.clone());
        tokio::spawn(run(self.clone(), key, feed));
        Some(sub)
    }

    fn remove(&self, key: Key, feed: &Arc<Feed>) {
        let mut live = self.live.lock().unwrap();
        if live.get(&key).is_some_and(|f| Arc::ptr_eq(f, feed)) {
            live.remove(&key);
        }
    }

    /// Stops a camera's streams, so that those watching connect to new ones. Starts
    /// nothing by itself. Returns how many there were.
    pub fn restart(&self, cam: u32) -> usize {
        let live = self.live.lock().unwrap();
        let mine = live.iter().filter(|((c, _), _)| *c == cam);
        mine.map(|(_, feed)| {
            feed.restart.store(true, Relaxed);
            feed.stop.notify_one();
        })
        .count()
    }

    /// A camera's running streams, and how it did before them.
    pub fn health(&self, cam: u32) -> (Vec<Stream>, Past) {
        let live = self.live.lock().unwrap();
        let mut past = self.past.lock().unwrap().get(&cam).cloned();
        let past = past.get_or_insert_default();
        let mut streams = Vec::new();
        for (&(_, quality), feed) in live.iter().filter(|((c, _), _)| *c == cam) {
            let s = feed.state.lock().unwrap();
            let last = s.recent.back().map(|r| r.0);
            past.video = past.video.max(last);
            streams.push(Stream {
                quality,
                viewers: s.watching(),
                running: feed.started.elapsed(),
                quiet: last.map(|t| t.elapsed()),
                rate: rate(&s.recent),
            });
        }
        streams.sort_by_key(|s| s.quality.path_index());
        (streams, past.clone())
    }

    /// Remembers how a stream ended.
    fn note(&self, cam: u32, feed: &Feed, trouble: Option<String>) {
        let video = feed.state.lock().unwrap().recent.back().map(|r| r.0);
        let mut all = self.past.lock().unwrap();
        let past = all.entry(cam).or_default();
        past.video = past.video.max(video);
        past.trouble = trouble.map(|why| (Instant::now(), why));
    }

    /// Number of ffmpeg processes currently running for viewers.
    #[cfg(test)]
    fn running(&self) -> usize {
        self.live.lock().unwrap().len()
    }
}

/// Pictures and bits a second between the first and last of these fragments.
fn rate(recent: &VecDeque<(Instant, usize, u32)>) -> Option<(f64, f64)> {
    let (first, last) = (recent.front()?, recent.back()?);
    let seconds = last.0.duration_since(first.0).as_secs_f64();
    if seconds < 1.0 {
        return None;
    }
    // The first one marks the beginning; what it holds arrived before that.
    let rest = recent.iter().skip(1);
    let (bytes, pictures) = rest.fold((0, 0), |sum, r| (sum.0 + r.1, sum.1 + r.2));
    Some((f64::from(pictures) / seconds, bytes as f64 * 8.0 / seconds))
}

impl FeedState {
    fn watching(&self) -> usize {
        self.viewers.values().sum()
    }

    fn is_full_for(&self, device: &str) -> bool {
        let mine = self.viewers.get(device).copied().unwrap_or(0);
        self.watching() >= MAX_VIEWERS || mine >= MAX_FROM_ONE
    }
}

impl Feed {
    fn new(tx: broadcast::Sender<Chunk>) -> Self {
        Feed {
            started: Instant::now(),
            state: Mutex::new(FeedState {
                tx: Some(tx),
                ..FeedState::default()
            }),
            stop: Notify::new(),
            restart: AtomicBool::new(false),
        }
    }

    fn subscribe(feed: &Arc<Self>, shared: bool, device: &str) -> Option<Subscription> {
        let mut s = feed.state.lock().unwrap();
        let rx = s.tx.as_ref()?.subscribe();
        *s.viewers.entry(device.to_string()).or_default() += 1;
        s.idle_generation += 1;
        let has_keyframe = s.gop_valid && !s.gop.is_empty();
        let mut backlog: Vec<Bytes> = s.init.iter().cloned().collect();
        if has_keyframe {
            backlog.extend(s.gop.iter().cloned());
        }
        Some(Subscription {
            backlog,
            has_keyframe,
            rx,
            shared,
            feed: feed.clone(),
            device: device.to_string(),
        })
    }

    fn leave(self: &Arc<Self>, device: &str) {
        let mut s = self.state.lock().unwrap();
        if let Some(mine) = s.viewers.get_mut(device) {
            *mine -= 1;
            if *mine == 0 {
                s.viewers.remove(device);
            }
        }
        if !s.viewers.is_empty() || s.tx.is_none() {
            return;
        }
        s.idle_generation += 1;
        let generation = s.idle_generation;
        let feed = self.clone();
        // Absent while the runtime shuts down, when ffmpeg is being stopped anyway.
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                tokio::time::sleep(LINGER).await;
                let s = feed.state.lock().unwrap();
                if s.viewers.is_empty() && s.idle_generation == generation {
                    feed.stop.notify_one();
                }
            });
        }
    }

    fn publish(&self, segment: Segment) -> Result<(), String> {
        let mut s = self.state.lock().unwrap();
        let chunk = match segment {
            Segment::Init(bytes) => {
                s.init = Some(bytes.clone());
                Chunk { bytes, key: true }
            }
            Segment::Fragment {
                bytes,
                key,
                pictures,
            } => {
                let now = Instant::now();
                s.recent.push_back((now, bytes.len(), pictures));
                while s.recent.front().is_some_and(|r| now - r.0 > RATE_OVER) {
                    s.recent.pop_front();
                }
                if key {
                    s.gop.clear();
                    s.gop_bytes = 0;
                    s.gop_valid = true;
                }
                if s.gop_valid {
                    s.gop_bytes += bytes.len();
                    if s.gop_bytes > MAX_GOP_BYTES {
                        s.gop.clear();
                        s.gop_valid = false;
                    } else {
                        s.gop.push(bytes.clone());
                    }
                }
                Chunk { bytes, key }
            }
        };
        s.queued_bytes += chunk.bytes.len();
        s.queued.push_back(chunk.bytes.len());
        if s.queued.len() > CHANNEL_CAPACITY {
            s.queued_bytes -= s.queued.pop_front().unwrap_or(0);
        }
        if s.queued_bytes > MAX_QUEUED_BYTES {
            return Err("the camera is sending too much data".into());
        }
        if let Some(tx) = &s.tx {
            // An error only means nobody is watching right now.
            let _ = tx.send(chunk);
        }
        Ok(())
    }

    fn close(&self) {
        let mut s = self.state.lock().unwrap();
        s.tx = None;
        s.init = None;
        s.gop.clear();
    }
}

async fn run(feeds: Arc<Feeds>, key: Key, feed: Arc<Feed>) {
    let (cam, quality) = key;
    let label = quality.label();
    let started = Instant::now();
    let (reason, status, said) = match spawn_ffmpeg(&feeds, cam, quality) {
        Ok((mut child, errors)) => {
            let _counted = Running::new();
            let reason = pump(&mut child, &feed).await;
            let _ = child.start_kill();
            let status = child
                .wait()
                .await
                .map_or_else(|_| String::new(), |s| s.to_string());
            // It ends with ffmpeg, but nothing should wait if it does not.
            let said = tokio::time::timeout(Duration::from_secs(1), errors).await;
            let said = said.ok().and_then(Result::ok).unwrap_or_default();
            (reason, status, said)
        }
        Err(e) => {
            let reason = format!("failed to start ffmpeg: {e}");
            (Some(reason), String::new(), String::new())
        }
    };
    // Being told to stop is not trouble.
    let asked = reason.is_none();
    let reason = reason.unwrap_or_else(|| {
        if feed.restart.load(Relaxed) {
            "restarted from Admin".into()
        } else {
            format!("no viewers for {} s", LINGER.as_secs())
        }
    });
    feeds.note(
        cam,
        &feed,
        (!asked).then(|| match said.as_str() {
            "" => format!("{reason} (ffmpeg {status})"),
            said => format!("{reason}: {said}"),
        }),
    );
    feeds.remove(key, &feed);
    feed.close();
    eprintln!(
        "camera {cam} ({label}): stream stopped after {:.0}s: {reason} (ffmpeg {status})",
        started.elapsed().as_secs_f64()
    );
}

fn rtsp_input(cfg: &Config, cam: u32, quality: Quality) -> Vec<String> {
    let mut args = RTSP_INPUT.to_vec();
    args.extend(["-fflags", "+genpts+nobuffer", "-flags", "low_delay"]);
    args.extend(FAST_PROBE);
    let mut args: Vec<String> = args.into_iter().map(Into::into).collect();
    args.extend(["-i".into(), rtsp_url(cfg, cam, quality)]);
    args
}

fn spawn_ffmpeg(
    feeds: &Feeds,
    cam: u32,
    quality: Quality,
) -> std::io::Result<(Child, JoinHandle<String>)> {
    let cfg = &feeds.cfg;
    let input = (feeds.input)(cfg, cam, quality);
    let mut args = vec!["-hide_banner", "-loglevel", "error"];
    args.extend(input.iter().map(String::as_str));
    args.extend([
        "-an",
        "-c:v",
        "copy",
        "-f",
        "mp4",
        "-movflags",
        "+frag_keyframe+empty_moov+default_base_moof",
        "-frag_duration",
        "200000",
        "pipe:1",
    ]);
    let mut child = ffmpeg()
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stderr = child.stderr.take().ok_or(std::io::ErrorKind::BrokenPipe)?;
    let prefix = format!("camera {cam} ({})", quality.label());
    let cfg = cfg.clone();
    let clean = move |text: &str| loggable(text, &cfg);
    Ok((child, log_stderr(stderr, prefix, clean)))
}

/// Reads ffmpeg's output into the feed. Returns why that failed, or `None` once told to
/// stop.
async fn pump(child: &mut Child, feed: &Feed) -> Option<String> {
    let Some(stdout) = child.stdout.as_mut() else {
        return Some("ffmpeg has no output".into());
    };
    let mut splitter = Splitter::default();
    loop {
        splitter.buffer().reserve(CHUNK_SIZE);
        tokio::select! {
            read = tokio::time::timeout(READ_TIMEOUT, stdout.read_buf(splitter.buffer())) => {
                match read {
                    Err(_) => return Some("no video from ffmpeg for 20 s".into()),
                    Ok(Ok(0)) => return Some("ffmpeg stopped sending".into()),
                    Ok(Err(e)) => return Some(format!("error reading ffmpeg output: {e}")),
                    Ok(Ok(_)) => {}
                }
                loop {
                    match splitter.next_segment() {
                        Ok(Some(segment)) => {
                            if let Err(e) = feed.publish(segment) {
                                return Some(e);
                            }
                        }
                        Ok(None) => break,
                        Err(e) => return Some(e),
                    }
                }
            }
            () = feed.stop.notified() => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed() -> Arc<Feed> {
        let (tx, _) = broadcast::channel(CHANNEL_CAPACITY);
        Arc::new(Feed::new(tx))
    }

    fn frag(byte: u8, key: bool) -> Segment {
        Segment::Fragment {
            bytes: Bytes::from(vec![byte]),
            key,
            pictures: 1,
        }
    }

    fn firsts(chunks: &[Bytes]) -> Vec<u8> {
        chunks.iter().map(|b| b[0]).collect()
    }

    #[tokio::test]
    async fn late_joiner_gets_init_and_fragments_since_last_keyframe() {
        let f = feed();
        let first = Feed::subscribe(&f, false, "a").unwrap();
        assert!(first.backlog.is_empty() && !first.has_keyframe);

        f.publish(Segment::Init(Bytes::from_static(b"I"))).unwrap();
        f.publish(frag(1, true)).unwrap();
        f.publish(frag(2, false)).unwrap();
        f.publish(frag(3, true)).unwrap();
        f.publish(frag(4, false)).unwrap();

        let late = Feed::subscribe(&f, true, "a").unwrap();
        assert!(late.has_keyframe && late.shared);
        assert_eq!(firsts(&late.backlog), [b'I', 3, 4]);

        // Nothing is lost or repeated between the backlog and the live channel.
        let mut late_rx = late.rx.resubscribe();
        f.publish(frag(5, false)).unwrap();
        assert_eq!(late_rx.recv().await.unwrap().bytes[0], 5);
    }

    #[tokio::test]
    async fn oversized_keyframe_interval_is_not_cached() {
        let f = feed();
        f.publish(Segment::Init(Bytes::from_static(b"I"))).unwrap();
        f.publish(frag(1, true)).unwrap();
        f.publish(Segment::Fragment {
            bytes: Bytes::from(vec![2; MAX_GOP_BYTES]),
            key: false,
            pictures: 1,
        })
        .unwrap();
        let sub = Feed::subscribe(&f, true, "a").unwrap();
        assert!(!sub.has_keyframe);
        assert_eq!(firsts(&sub.backlog), [b'I']);
        f.publish(frag(3, true)).unwrap();
        assert!(Feed::subscribe(&f, true, "a").unwrap().has_keyframe);
    }

    #[tokio::test]
    async fn closed_feed_refuses_viewers_and_ends_receivers() {
        let f = feed();
        let mut sub = Feed::subscribe(&f, false, "a").unwrap();
        f.close();
        assert!(Feed::subscribe(&f, true, "a").is_none());
        assert!(matches!(
            sub.rx.recv().await,
            Err(broadcast::error::RecvError::Closed)
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn stops_only_after_linger_with_no_viewers() {
        let f = feed();
        let stopped = || {
            let f = f.clone();
            async move {
                tokio::time::timeout(Duration::from_millis(1), f.stop.notified())
                    .await
                    .is_ok()
            }
        };
        let a = Feed::subscribe(&f, false, "a").unwrap();
        drop(a);
        tokio::time::sleep(LINGER / 2).await;
        // A viewer arriving during the linger cancels the pending stop.
        let b = Feed::subscribe(&f, true, "a").unwrap();
        tokio::time::sleep(LINGER).await;
        assert!(!stopped().await);
        drop(b);
        tokio::time::sleep(LINGER.saturating_sub(Duration::from_secs(1))).await;
        assert!(!stopped().await);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(stopped().await);
    }

    #[tokio::test]
    async fn feeds_share_by_camera_and_quality() {
        let cfg = Arc::new(Config::from_lookup(|k| {
            (k == "DVR_HOST").then(|| "127.0.0.1".to_string())
        }));
        let feeds = Feeds::new(cfg);
        let a = feeds.join(1, Quality::Main, "a").unwrap();
        let b = feeds.join(1, Quality::Main, "a").unwrap();
        let c = feeds.join(1, Quality::Sub, "a").unwrap();
        assert!(!a.shared && b.shared && !c.shared);
        assert_eq!(feeds.running(), 2);

        let more: Vec<_> = (2..MAX_VIEWERS)
            .map(|n| feeds.join(1, Quality::Main, &n.to_string()).unwrap())
            .collect();
        assert!(feeds.join(1, Quality::Main, "z").is_none(), "full");
        drop(more);
        assert!(feeds.join(1, Quality::Main, "a").is_some());
    }

    #[tokio::test]
    async fn one_device_cannot_take_every_place() {
        let feeds = Feeds::new(Arc::new(Config::from_lookup(|_| None)));
        let mut lost: Vec<_> = (0..MAX_FROM_ONE)
            .map(|_| feeds.join(1, Quality::Main, "lost").unwrap())
            .collect();
        assert!(feeds.join(1, Quality::Main, "lost").is_none());
        assert!(feeds.join(1, Quality::Main, "other").is_some());
        assert!(
            feeds.join(1, Quality::Sub, "lost").is_some(),
            "another stream"
        );
        lost.pop();
        lost.push(feeds.join(1, Quality::Main, "lost").expect("one has left"));
        assert!(feeds.join(1, Quality::Main, "lost").is_none());

        drop(lost);
        let live = feeds.live.lock().unwrap();
        let state = live[&(1, Quality::Main)].state.lock().unwrap();
        assert!(state.viewers.is_empty(), "nobody is remembered for nothing");
    }

    #[test]
    fn stream_that_would_fill_memory_is_stopped() {
        let f = feed();
        let big = || Segment::Fragment {
            bytes: Bytes::from(vec![0; MAX_QUEUED_BYTES / 8]),
            key: true,
            pictures: 1,
        };
        for _ in 0..8 {
            f.publish(big()).unwrap();
        }
        assert!(f.publish(big()).is_err());

        // Old fragments leave the total as they leave the channel.
        let f = feed();
        for _ in 0..CHANNEL_CAPACITY * 3 {
            f.publish(Segment::Fragment {
                bytes: Bytes::from(vec![0; MAX_QUEUED_BYTES / CHANNEL_CAPACITY]),
                key: true,
                pictures: 1,
            })
            .unwrap();
        }
    }

    #[test]
    fn rates_are_of_what_arrived_in_between() {
        let t = Instant::now();
        let at = |ms: u64, bytes, pictures| (t + Duration::from_millis(ms), bytes, pictures);
        let recent = |list: &[(Instant, usize, u32)]| rate(&list.iter().copied().collect());
        assert_eq!(recent(&[]), None);
        assert_eq!(
            recent(&[at(0, 9000, 3), at(200, 9000, 3)]),
            None,
            "too short"
        );
        let steady: Vec<_> = (0..=10).map(|n| at(n * 200, 5000, 3)).collect();
        assert_eq!(recent(&steady), Some((15.0, 200_000.0)));
    }

    #[tokio::test]
    async fn health_shows_what_runs_and_what_ran() {
        let cfg = Arc::new(Config::from_lookup(|_| None));
        let feeds = Feeds::new(cfg);
        assert!(feeds.health(1).0.is_empty() && feeds.health(1).1.video.is_none());
        let f = feed();
        let _viewer = Feed::subscribe(&f, false, "a").unwrap();
        feeds
            .live
            .lock()
            .unwrap()
            .insert((1, Quality::Main), f.clone());
        assert!(feeds.health(1).0[0].quiet.is_none(), "nothing arrived yet");
        f.publish(frag(1, true)).unwrap();
        let (streams, past) = feeds.health(1);
        assert_eq!((streams.len(), streams[0].viewers), (1, 1));
        assert!(streams[0].quiet.is_some() && past.video.is_some());
        assert!(feeds.health(2).0.is_empty());

        assert_eq!((feeds.restart(2), feeds.restart(1)), (0, 1));
        f.stop.notified().await;
        feeds.note(1, &f, Some("it broke".into()));
        feeds.remove((1, Quality::Main), &f);
        let (streams, past) = feeds.health(1);
        assert!(streams.is_empty() && past.video.is_some());
        assert_eq!(past.trouble.unwrap().1, "it broke");
    }
}
