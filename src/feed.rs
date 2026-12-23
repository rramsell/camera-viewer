//! One ffmpeg per camera and quality, shared by everyone watching it.
//!
//! ffmpeg's fragmented MP4 is split into the initialization segment and media
//! fragments. The feed keeps the initialization segment and the fragments since
//! the last keyframe, so a viewer who joins a running feed starts playing at once.
//! After the last viewer leaves, ffmpeg keeps running briefly so that switching
//! back to a camera, or reconnecting, is instant too.

use std::collections::{HashMap, VecDeque};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::sync::{broadcast, Notify};

use crate::config::{Config, Quality};
use crate::mp4::{Segment, Splitter};
use crate::stream::{log_stderr, rtsp_url, FAST_PROBE, RTSP_INPUT};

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
/// ffmpeg exits by itself when the DVR stalls; this is a backstop.
const READ_TIMEOUT: Duration = Duration::from_secs(20);
/// Matches the Linux pipe buffer, so one read usually drains it.
const CHUNK_SIZE: usize = 64 * 1024;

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
}

pub struct Feed {
    state: Mutex<FeedState>,
    stop: Notify,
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
    viewers: usize,
    /// Changes whenever a viewer joins or the last one leaves, so a pending
    /// linger timeout can tell it is out of date.
    idle_generation: u64,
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
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.feed.leave();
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
        })
    }

    /// Joins the running feed for this camera and quality, starting one if needed.
    /// Returns `None` if it already has as many viewers as allowed.
    pub fn join(self: &Arc<Self>, cam: u32, quality: Quality) -> Option<Subscription> {
        let key = (cam, quality);
        let mut live = self.live.lock().unwrap();
        if let Some(feed) = live.get(&key) {
            if feed.state.lock().unwrap().viewers >= MAX_VIEWERS {
                return None;
            }
            if let Some(sub) = Feed::subscribe(feed, true) {
                return Some(sub);
            }
        }
        let (tx, _) = broadcast::channel(CHANNEL_CAPACITY);
        let feed = Arc::new(Feed {
            state: Mutex::new(FeedState {
                tx: Some(tx),
                ..FeedState::default()
            }),
            stop: Notify::new(),
        });
        let sub = Feed::subscribe(&feed, false).expect("a new feed is open");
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

    /// Number of ffmpeg processes currently running for viewers.
    #[cfg(test)]
    fn running(&self) -> usize {
        self.live.lock().unwrap().len()
    }
}

impl Feed {
    fn subscribe(feed: &Arc<Self>, shared: bool) -> Option<Subscription> {
        let mut s = feed.state.lock().unwrap();
        let rx = s.tx.as_ref()?.subscribe();
        s.viewers += 1;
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
        })
    }

    fn leave(self: &Arc<Self>) {
        let mut s = self.state.lock().unwrap();
        s.viewers = s.viewers.saturating_sub(1);
        if s.viewers > 0 || s.tx.is_none() {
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
                if s.viewers == 0 && s.idle_generation == generation {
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
            Segment::Fragment { bytes, key } => {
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
    let (reason, status) = match spawn_ffmpeg(&feeds, cam, quality) {
        Ok(mut child) => {
            let reason = pump(&mut child, &feed).await;
            let _ = child.start_kill();
            let status = child
                .wait()
                .await
                .map_or_else(|_| String::new(), |s| s.to_string());
            (reason, status)
        }
        Err(e) => (format!("failed to start ffmpeg: {e}"), String::new()),
    };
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

fn spawn_ffmpeg(feeds: &Feeds, cam: u32, quality: Quality) -> std::io::Result<Child> {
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
    let mut child = Command::new("ffmpeg")
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    if let Some(stderr) = child.stderr.take() {
        log_stderr(
            stderr,
            format!("camera {cam} ({})", quality.label()),
            cfg.clone(),
        );
    }
    Ok(child)
}

/// Reads ffmpeg's output into the feed until it stops or nobody is watching.
async fn pump(child: &mut Child, feed: &Feed) -> String {
    let Some(stdout) = child.stdout.as_mut() else {
        return "ffmpeg has no output".into();
    };
    let mut splitter = Splitter::default();
    loop {
        splitter.buffer().reserve(CHUNK_SIZE);
        tokio::select! {
            read = tokio::time::timeout(READ_TIMEOUT, stdout.read_buf(splitter.buffer())) => {
                match read {
                    Err(_) => return "no video from ffmpeg for 20 s".into(),
                    Ok(Ok(0)) => return "ffmpeg stopped sending".into(),
                    Ok(Err(e)) => return format!("error reading ffmpeg output: {e}"),
                    Ok(Ok(_)) => {}
                }
                loop {
                    match splitter.next_segment() {
                        Ok(Some(segment)) => {
                            if let Err(e) = feed.publish(segment) {
                                return e;
                            }
                        }
                        Ok(None) => break,
                        Err(e) => return e,
                    }
                }
            }
            () = feed.stop.notified() => return format!("no viewers for {} s", LINGER.as_secs()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed() -> Arc<Feed> {
        let (tx, _) = broadcast::channel(CHANNEL_CAPACITY);
        Arc::new(Feed {
            state: Mutex::new(FeedState {
                tx: Some(tx),
                ..FeedState::default()
            }),
            stop: Notify::new(),
        })
    }

    fn frag(byte: u8, key: bool) -> Segment {
        Segment::Fragment {
            bytes: Bytes::from(vec![byte]),
            key,
        }
    }

    fn firsts(chunks: &[Bytes]) -> Vec<u8> {
        chunks.iter().map(|b| b[0]).collect()
    }

    #[tokio::test]
    async fn late_joiner_gets_init_and_fragments_since_last_keyframe() {
        let f = feed();
        let first = Feed::subscribe(&f, false).unwrap();
        assert!(first.backlog.is_empty() && !first.has_keyframe);

        f.publish(Segment::Init(Bytes::from_static(b"I"))).unwrap();
        f.publish(frag(1, true)).unwrap();
        f.publish(frag(2, false)).unwrap();
        f.publish(frag(3, true)).unwrap();
        f.publish(frag(4, false)).unwrap();

        let late = Feed::subscribe(&f, true).unwrap();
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
        })
        .unwrap();
        let sub = Feed::subscribe(&f, true).unwrap();
        assert!(!sub.has_keyframe);
        assert_eq!(firsts(&sub.backlog), [b'I']);
        f.publish(frag(3, true)).unwrap();
        assert!(Feed::subscribe(&f, true).unwrap().has_keyframe);
    }

    #[tokio::test]
    async fn closed_feed_refuses_viewers_and_ends_receivers() {
        let f = feed();
        let mut sub = Feed::subscribe(&f, false).unwrap();
        f.close();
        assert!(Feed::subscribe(&f, true).is_none());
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
        let a = Feed::subscribe(&f, false).unwrap();
        drop(a);
        tokio::time::sleep(LINGER / 2).await;
        // A viewer arriving during the linger cancels the pending stop.
        let b = Feed::subscribe(&f, true).unwrap();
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
        let a = feeds.join(1, Quality::Main).unwrap();
        let b = feeds.join(1, Quality::Main).unwrap();
        let c = feeds.join(1, Quality::Sub).unwrap();
        assert!(!a.shared && b.shared && !c.shared);
        assert_eq!(feeds.running(), 2);

        let more: Vec<_> = (2..MAX_VIEWERS)
            .map(|_| feeds.join(1, Quality::Main).unwrap())
            .collect();
        assert!(feeds.join(1, Quality::Main).is_none(), "full");
        drop(more);
        assert!(feeds.join(1, Quality::Main).is_some());
    }

    #[test]
    fn stream_that_would_fill_memory_is_stopped() {
        let f = feed();
        let big = || Segment::Fragment {
            bytes: Bytes::from(vec![0; MAX_QUEUED_BYTES / 8]),
            key: true,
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
            })
            .unwrap();
        }
    }
}
