//! A DVR for tests: a TCP server that speaks the protocol and can misbehave.
//! Its video is real H.264, made here, so ffmpeg accepts it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use time::PrimitiveDateTime;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::clock::{local_time, parse_time};
use super::codec::unscramble;
use super::wire::{plain_reply, reply};
use super::{Dvr, Timing};

pub const USER: &str = "viewer";
pub const PASSWORD: &str = "invented-password";
pub const SESSION: u32 = 0x5E55_1014;
const FPS: u64 = 15;
/// As with the real DVR, keyframes are not on whole seconds, and playback starts at
/// the first one after the time asked for.
pub const KEYFRAME_OFFSET: u64 = 173_000;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Search {
    Normal,
    Slow(Duration),
    /// Answers with this error.
    Refuse(u16),
    /// Never answers.
    Silent,
    Garbage,
    /// Claims a body of 4 GB.
    Oversized,
    /// Closes the connection.
    Drop,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Video {
    Normal,
    /// Closes the connection in the middle of this frame, once.
    DropAt(usize),
    /// Goes silent after this many frames.
    StallAfter(usize),
    Garbage,
    /// One frame whose fragments never stop growing.
    HugeFrame,
    /// Refuses to open.
    Refuse(u16),
    /// Goes on past the time asked for, without end.
    Endless,
    /// The same, but the time of the frames stands still.
    Frozen,
    /// Goes on without end, and never sends a keyframe.
    NoKeyframe,
    /// After this many frames, sends a byte now and then, and never a whole frame.
    Trickle(usize),
    /// Sends each frame only after this long.
    Slow(Duration),
    /// Leaves out these many seconds after the first two, every time.
    Gap(u64),
    /// From one second to another, sends only one frame every two seconds.
    Sparse(u64, u64),
    /// Many fragments of frames that are never whole, and then the end.
    Crumbs,
}

pub struct Script {
    pub login_ack: u16,
    /// Accepts connections but never answers a login.
    pub login_silent: bool,
    /// Camera number, start and end.
    pub recordings: Vec<(u32, PrimitiveDateTime, PrimitiveDateTime)>,
    pub search: Search,
    pub video: Video,
    /// Days whose searches fail.
    pub refused_days: Vec<time::Date>,
    /// Real pictures for each camera, repeated for as long as a recording lasts.
    pub pictures: HashMap<u32, Vec<Vec<u8>>>,
    /// Extra bytes of padding in every frame, to move more data.
    pub padding: usize,
    /// Seconds of video missing at the end, although the recording is listed as longer.
    pub ends_early: u64,
}

pub struct Fake {
    pub port: u16,
    pub script: Mutex<Script>,
    /// Type and sub-type of every message received.
    pub received: Mutex<Vec<(u16, u16)>>,
    /// Camera and start time of every playback opened.
    pub opened: Mutex<Vec<(u32, PrimitiveDateTime)>>,
    pub connections: AtomicUsize,
    pub playbacks: AtomicUsize,
    pub video_bytes: AtomicU64,
}

/// Counts something for as long as it exists.
struct Open<'a>(&'a AtomicUsize);

impl<'a> Open<'a> {
    fn new(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, SeqCst);
        Open(count)
    }
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}

pub fn at(text: &str) -> PrimitiveDateTime {
    parse_time(text).unwrap()
}

/// Short times, so that tests of time limits are quick.
pub fn quick() -> Timing {
    Timing {
        reply: Duration::from_millis(500),
        search: Duration::from_millis(500),
        keepalive: Duration::from_millis(50),
        silence: Duration::from_millis(400),
        idle: Duration::from_secs(60),
        login_spacing: Duration::from_millis(100),
        refused: Duration::from_secs(60),
        too_many_users: Duration::from_millis(300),
        ask_again: Duration::from_millis(60),
        frame: Duration::from_secs(3),
        slot: Duration::from_millis(100),
        release: Duration::from_secs(60),
        paused: Duration::from_secs(60),
    }
}

impl Fake {
    pub async fn start() -> Arc<Self> {
        Self::start_on("127.0.0.1:0").await
    }

    pub async fn start_on(address: &str) -> Arc<Self> {
        let listener = TcpListener::bind(address).await.unwrap();
        let fake = Arc::new(Fake {
            port: listener.local_addr().unwrap().port(),
            script: Mutex::new(Script {
                login_ack: 0,
                login_silent: false,
                recordings: vec![
                    (1, at("2026-12-10T08:00:00"), at("2026-12-10T08:00:20")),
                    (1, at("2026-12-10T09:30:00"), at("2026-12-10T09:31:00")),
                    (2, at("2026-12-10T10:00:00"), at("2026-12-10T10:00:05")),
                ],
                search: Search::Normal,
                video: Video::Normal,
                refused_days: Vec::new(),
                pictures: HashMap::new(),
                padding: 0,
                ends_early: 0,
            }),
            received: Mutex::default(),
            opened: Mutex::default(),
            connections: AtomicUsize::new(0),
            playbacks: AtomicUsize::new(0),
            video_bytes: AtomicU64::new(0),
        });
        let server = fake.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let fake = server.clone();
                tokio::spawn(async move {
                    let _open = Open::new(&fake.connections);
                    let _ = fake.serve(stream).await;
                });
            }
        });
        fake
    }

    pub fn client(&self, timing: Timing) -> Arc<Dvr> {
        Dvr::new("127.0.0.1", self.port, USER, PASSWORD, timing)
    }

    pub fn set(&self, change: impl FnOnce(&mut Script)) {
        change(&mut self.script.lock().unwrap());
    }

    pub fn count(&self, kind: u16) -> usize {
        let received = self.received.lock().unwrap();
        received.iter().filter(|m| m.0 == kind).count()
    }

    async fn serve(&self, mut stream: TcpStream) -> std::io::Result<()> {
        loop {
            let mut head = [0; 16];
            stream.read_exact(&mut head).await?;
            assert_eq!(head[..2], [2, 0], "mode 2, no extension");
            let h = unscramble(&head[2..]);
            let half = |i: usize| u16::from_le_bytes([h[i], h[i + 1]]);
            let word = |b: &[u8], i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
            let (kind, sub, sequence) = (half(2), half(4), word(&h, 10));
            assert_eq!(half(0), 0, "requests have no ack");
            let mut body = vec![0; word(&h, 6) as usize];
            stream.read_exact(&mut body).await?;
            let body = unscramble(&body);
            self.received.lock().unwrap().push((kind, sub));

            match (kind, sub) {
                (0x1F, 0) => {
                    assert_eq!(body.len(), 80);
                    assert_eq!(&body[..USER.len()], USER.as_bytes());
                    assert_eq!(&body[36..36 + PASSWORD.len()], PASSWORD.as_bytes());
                    assert_eq!((word(&body, 72), word(&body, 76)), (0, 0x0200_0001));
                    let (ack, silent) = {
                        let s = self.script.lock().unwrap();
                        (s.login_ack, s.login_silent)
                    };
                    if silent {
                        continue;
                    }
                    let mut answer = vec![0; 0xA4];
                    answer[0xA0..].copy_from_slice(&SESSION.to_le_bytes());
                    // An unasked message first, which the client must ignore.
                    stream.write_all(&reply(0, 0x55, 9, b"news")).await?;
                    stream
                        .write_all(&reply(ack, kind, sequence, &answer))
                        .await?;
                }
                (0x20, 0) => stream.write_all(&reply(0, kind, sequence, b"")).await?,
                (0x6F, 0x65) => self.search(&mut stream, sequence, &body).await?,
                (0x79, 0) => return self.play(stream, sequence, &body).await,
                other => panic!("the client sent a message that is not allowed: {other:x?}"),
            }
        }
    }

    async fn search(
        &self,
        stream: &mut TcpStream,
        sequence: u32,
        body: &[u8],
    ) -> std::io::Result<()> {
        assert_eq!(body.len(), 136);
        let camera = u32::from_le_bytes(body[..4].try_into().unwrap()) + 1;
        let (from, to) = (read_time(&body[4..]), read_time(&body[12..]));
        let (mode, list) = {
            let s = self.script.lock().unwrap();
            let mine = s.recordings.iter().filter(|r| r.0 == camera);
            let list: Vec<u8> = mine
                .filter(|r| r.1 <= to && r.2 >= from)
                .flat_map(|r| record(r.1, r.2, 1_000_000))
                .collect();
            let refused = s.refused_days.contains(&from.date());
            (if refused { Search::Refuse(9) } else { s.search }, list)
        };
        // As the real DVR does: found nothing is ack 1 with no body.
        let found = plain_reply(u16::from(list.is_empty()), 0x6F, sequence, &list);
        let answer = match mode {
            Search::Normal => found,
            Search::Slow(wait) => {
                tokio::time::sleep(wait).await;
                found
            }
            Search::Refuse(ack) => plain_reply(ack, 0x6F, sequence, b""),
            Search::Silent => return Ok(()),
            Search::Garbage => plain_reply(0, 0x6F, sequence, &[0xA5; 60]),
            Search::Oversized => {
                // A header that promises far more than it sends.
                let mut head = Vec::new();
                for field in [0u16, 0x6F, 0] {
                    head.extend_from_slice(&field.to_le_bytes());
                }
                head.extend_from_slice(&u32::MAX.to_le_bytes());
                head.extend_from_slice(&sequence.to_le_bytes());
                [vec![2, 0], super::codec::scramble(&head)].concat()
            }
            Search::Drop => return Err(std::io::ErrorKind::ConnectionReset.into()),
        };
        stream.write_all(&answer).await
    }

    async fn play(&self, mut stream: TcpStream, sequence: u32, body: &[u8]) -> std::io::Result<()> {
        assert_eq!(body.len(), 68);
        assert_eq!(
            body[..4],
            SESSION.to_le_bytes(),
            "the session from the login"
        );
        let camera = u32::from_le_bytes(body[4..8].try_into().unwrap()) + 1;
        let (from, to) = (read_time(&body[12..]), read_time(&body[20..]));
        let _open = Open::new(&self.playbacks);
        self.opened.lock().unwrap().push((camera, from));
        let (video, padding, pictures, recording, missing) = {
            let s = self.script.lock().unwrap();
            let mut all = s.recordings.iter();
            let found = all.find(|r| r.0 == camera && r.1 <= from && r.2 >= from);
            let pictures = s.pictures.get(&camera).cloned().unwrap_or_default();
            (s.video, s.padding, pictures, found.copied(), s.ends_early)
        };
        if let Video::Refuse(ack) = video {
            return stream.write_all(&reply(ack, 0x79, sequence, b"")).await;
        }
        stream.write_all(&reply(0, 0x79, sequence, b"ok")).await?;
        let mut asked = [0; 16];
        stream.read_exact(&mut asked).await?;
        let h = unscramble(&asked[2..]);
        assert_eq!((h[2], h[4], h[6]), (0x7A, 0x79, 0), "a request for data");
        self.received.lock().unwrap().push((0x7A, 0x79));

        if video == Video::Garbage {
            let junk = super::testing::Random::new(7).bytes(200_000);
            stream.write_all(&junk).await?;
            return Ok(());
        }
        if video == Video::HugeFrame {
            for index in 0.. {
                let part = packet(0, 65_535, index, 1000, &[7; 60_000]);
                self.send_video(&mut stream, &part).await?;
            }
        }

        if video == Video::Crumbs {
            let crumbs: Vec<u8> = (0..6000)
                .flat_map(|n| packet(0, 9, 1, n, b"x"))
                .chain(end_marker())
                .collect();
            stream.write_all(&crumbs).await?;
        }

        // Frame `n` of a recording is the same however it is reached.
        let Some((_, start, end)) = recording else {
            return stream.write_all(&end_marker()).await;
        };
        let skip = (from - start).whole_seconds().unsigned_abs() * FPS;
        let seconds = (to.min(end) - start).whole_seconds().unsigned_abs() - missing;
        let endless = matches!(video, Video::Endless | Video::Frozen | Video::NoKeyframe);
        let until = if endless { u64::MAX } else { seconds * FPS };
        for n in skip..until {
            let data = match pictures.len() {
                0 if video == Video::NoKeyframe => h264::picture(n - n % FPS + 1, padding),
                0 => h264::picture(n, padding),
                len => pictures[usize::try_from(n).unwrap() % len].clone(),
            };
            let micros =
                start.assume_utc().unix_timestamp().unsigned_abs() * 1_000_000 + KEYFRAME_OFFSET;
            let shown = if video == Video::Frozen { skip } else { n };
            let frame = frame(n, micros + shown * 1_000_000 / FPS, &data);
            let sent = usize::try_from(n - skip).unwrap();
            match video {
                Video::DropAt(at) if at == sent => {
                    stream
                        .write_all(&packets(&frame)[..frame.len() / 2])
                        .await?;
                    self.set(|s| s.video = Video::Normal);
                    return Ok(());
                }
                Video::StallAfter(after) if after == sent => {
                    // Reads the repeated requests, and ends when the client gives up.
                    while stream.read_exact(&mut asked).await.is_ok() {
                        self.received.lock().unwrap().push((0x7A, 0x79));
                    }
                    return Ok(());
                }
                Video::Trickle(after) if after == sent => {
                    for byte in packets(&frame) {
                        self.send_video(&mut stream, &[byte]).await?;
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                }
                Video::Slow(wait) => {
                    tokio::time::sleep(wait).await;
                    self.send_video(&mut stream, &packets(&frame)).await?;
                }
                Video::Gap(long) if (2 * FPS..(2 + long) * FPS).contains(&n) => {}
                Video::Sparse(a, b) if (a * FPS..b * FPS).contains(&n) && n % (2 * FPS) != 0 => {}
                _ => self.send_video(&mut stream, &packets(&frame)).await?,
            }
        }
        stream.write_all(&end_marker()).await?;
        // The client closes the connection.
        let _ = stream.read(&mut asked).await;
        Ok(())
    }

    /// Writes video, but also notices if the client closes the connection.
    async fn send_video(&self, stream: &mut TcpStream, data: &[u8]) -> std::io::Result<()> {
        let (mut read, mut write) = stream.split();
        let mut byte = [0];
        tokio::select! {
            sent = write.write_all(data) => {
                self.video_bytes.fetch_add(data.len() as u64, SeqCst);
                sent
            }
            _ = async {
                while matches!(read.read(&mut byte).await, Ok(n) if n > 0) {}
            } => Err(std::io::ErrorKind::ConnectionReset.into()),
        }
    }
}

fn read_time(b: &[u8]) -> PrimitiveDateTime {
    let year = i32::from(u16::from_le_bytes([b[0], b[1]]));
    assert_eq!(b[7], 0);
    local_time((year, b[2], b[3]), (b[4], b[5], b[6])).unwrap()
}

fn put_time(t: PrimitiveDateTime) -> [u8; 8] {
    let y = u16::try_from(t.year()).unwrap().to_le_bytes();
    let (month, day) = (u8::from(t.month()), t.day());
    [y[0], y[1], month, day, t.hour(), t.minute(), t.second(), 0]
}

/// One entry in a search reply, with a few bytes more than the DVR sends today.
pub fn record(start: PrimitiveDateTime, end: PrimitiveDateTime, size: u32) -> Vec<u8> {
    let mut out = 32u32.to_le_bytes().to_vec();
    out.extend(put_time(start));
    out.extend(put_time(end));
    out.extend([0; 4]);
    out.extend(size.to_le_bytes());
    out.extend([0; 4]);
    out
}

pub fn packet(flags: u8, count: u16, index: u16, frame_size: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![4, flags];
    out.extend(count.to_le_bytes());
    out.extend(frame_size.to_le_bytes());
    out.extend(index.to_le_bytes());
    out.extend(u16::try_from(payload.len()).unwrap().to_le_bytes());
    out.extend([0xEE; 4]); // the extension that the 4 in the first byte announces
    out.extend(payload);
    out
}

pub fn end_marker() -> Vec<u8> {
    packet(2, 0, 0, 0, b"")
}

/// A frame as the DVR joins it: header, then H.264.
pub fn frame(counter: u64, micros: u64, data: &[u8]) -> Vec<u8> {
    let mut out = b"RSFm".to_vec();
    out.extend([
        if counter.is_multiple_of(FPS) {
            b'I'
        } else {
            b'P'
        },
        0,
        0,
        0,
    ]);
    out.extend((counter as u32).to_le_bytes());
    out.extend(u32::try_from(data.len()).unwrap().to_le_bytes());
    out.extend(micros.to_le_bytes());
    out.extend([0; 8]);
    out.extend(160u16.to_le_bytes());
    out.extend(160u16.to_le_bytes());
    out.extend([0; 4]);
    out.extend(data);
    out
}

/// A joined frame cut into packets, with a control message before it.
pub fn packets(frame: &[u8]) -> Vec<u8> {
    let parts: Vec<_> = frame.chunks(1400).collect();
    let count = u16::try_from(parts.len()).unwrap();
    let mut out = vec![2, 0, 0, 0];
    out.extend([0x11; 12]);
    for (i, part) in parts.iter().enumerate() {
        out.extend(packet(1, count, i as u16, frame.len() as u32, part));
    }
    out
}

/// The simplest valid H.264: uncompressed keyframes, and pictures in between that
/// repeat them.
pub mod h264 {
    const SIDE: u32 = 10; // in macroblocks of 16 pixels

    #[derive(Default)]
    struct Bits {
        out: Vec<u8>,
        used: usize,
    }

    impl Bits {
        fn put(&mut self, value: u32, count: u32) {
            for i in (0..count).rev() {
                if self.used.is_multiple_of(8) {
                    self.out.push(0);
                }
                let last = self.out.len() - 1;
                self.out[last] |= ((value >> i & 1) as u8) << (7 - self.used % 8);
                self.used += 1;
            }
        }

        /// Unsigned Exp-Golomb. Zero is also the signed code for zero.
        fn golomb(&mut self, value: u32) {
            let len = (value + 1).ilog2();
            self.put(0, len);
            self.put(value + 1, len + 1);
        }

        fn align(&mut self) {
            self.used = self.out.len() * 8;
        }

        /// Ends the unit, with a start code before it and its zeros escaped.
        fn unit(mut self, header: u8) -> Vec<u8> {
            self.put(1, 1);
            let mut out = vec![0, 0, 0, 1, header];
            let mut zeros = 0;
            for b in self.out {
                if zeros == 2 && b <= 3 {
                    out.push(3);
                    zeros = 0;
                }
                zeros = if b == 0 { zeros + 1 } else { 0 };
                out.push(b);
            }
            out
        }
    }

    fn parameter_sets() -> Vec<u8> {
        let mut sps = Bits::default();
        sps.put(0x42_C0_1E, 24); // constrained baseline, level 3
        for v in [0, 4, 2, 1] {
            sps.golomb(v); // id, 8-bit frame numbers, output in order, one reference
        }
        sps.put(0, 1);
        sps.golomb(SIDE - 1);
        sps.golomb(SIDE - 1);
        sps.put(0b1100, 4); // whole frames, direct 8x8, no cropping, no VUI
        let mut pps = Bits::default();
        pps.golomb(0);
        pps.golomb(0);
        pps.put(0, 2);
        for _ in 0..3 {
            pps.golomb(0);
        }
        pps.put(0, 3);
        for _ in 0..3 {
            pps.golomb(0);
        }
        pps.put(0b100, 3); // deblocking can be turned off per slice
        [sps.unit(0x67), pps.unit(0x68)].concat()
    }

    /// Picture `n` of a stream with a keyframe every 15. `padding` adds filler.
    pub fn picture(n: u64, padding: usize) -> Vec<u8> {
        let key = n.is_multiple_of(15);
        let mut out = if key { parameter_sets() } else { Vec::new() };
        let mut slice = Bits::default();
        slice.golomb(0);
        slice.golomb(if key { 7 } else { 5 });
        slice.golomb(0);
        slice.put((n % 15) as u32, 8);
        if key {
            slice.golomb((n / 15 % 2) as u32);
            slice.put(0, 2);
        } else {
            slice.put(0, 3);
        }
        slice.golomb(0);
        slice.golomb(1);
        if key {
            for _ in 0..SIDE * SIDE {
                slice.golomb(25); // raw samples
                slice.align();
                slice.out.extend([(n % 200) as u8 + 20; 384]);
                slice.align();
            }
        } else {
            slice.golomb(SIDE * SIDE); // skip every block
        }
        if padding > 0 {
            out.extend([0, 0, 0, 1, 0x0C]); // filler data
            out.extend(std::iter::repeat_n(0xFF, padding));
            out.push(0x80);
        }
        out.extend(slice.unit(if key { 0x65 } else { 0x41 }));
        out
    }
}
