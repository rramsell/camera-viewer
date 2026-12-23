//! Encoding and parsing of the DVR protocol, without any I/O. Every byte from the
//! DVR is untrusted: lengths are checked before memory is set aside for them.
//!
//! `Request` lists every message this program can send. `Encoded` can only be made
//! from one, and `link.rs` writes nothing else, so sending any other command, such
//! as the ones that change settings or format the disk, does not compile.

use std::collections::BTreeMap;

use bytes::{Buf, Bytes, BytesMut};
use time::{Date, PrimitiveDateTime, Time};

use super::clock::local_time;
use super::codec::{scramble, unscramble};
use super::DvrError;

const HEADER: usize = 16;
/// A message claiming more than this is corrupt.
const MAX_BODY: usize = 16 << 20;
/// Bodies larger than this are skipped unread. A day's list is a few kilobytes, and
/// unscrambling takes 32 times the body's size in memory.
const MAX_KEPT_BODY: usize = 1 << 20;
const CREDENTIAL: usize = 36;
const ALL_TYPES: u32 = 0xFFFF_FFFF;

/// The most memory one frame's fragments may use, whatever their headers claim.
pub const MAX_FRAME: usize = 16 << 20;
const PACKET_HEADER: usize = 12;
const FRAME_HEADER: usize = 40;

/// Proof of a signed-in main connection. A secret, so it has no `Debug` output.
#[derive(Clone, Copy)]
pub struct SessionId(u32);

/// A username and password known to fit the login message.
#[derive(Clone)]
pub struct Login {
    user: [u8; CREDENTIAL],
    password: [u8; CREDENTIAL],
}

impl Login {
    /// Returns `None` if either is too long to send in full.
    pub fn new(user: &str, password: &str) -> Option<Self> {
        let padded = |text: &str| {
            let mut out = [0; CREDENTIAL];
            out.get_mut(..text.len())?.copy_from_slice(text.as_bytes());
            Some(out)
        };
        Some(Login {
            user: padded(user)?,
            password: padded(password)?,
        })
    }
}

/// A camera, numbered from 0 on the wire but from 1 everywhere else.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Channel(u32);

impl Channel {
    pub fn of_camera(camera: u32) -> Option<Self> {
        camera.checked_sub(1).map(Channel)
    }
}

/// Everything that can be sent to the DVR. Do not add to this: see
/// `docs/DVR_PROTOCOL.md`, "Allowed messages".
pub enum Request<'a> {
    Login(&'a Login),
    Keepalive,
    Search {
        channel: Channel,
        day: Date,
    },
    OpenPlayback {
        session: SessionId,
        channel: Channel,
        start: PrimitiveDateTime,
        end: PrimitiveDateTime,
    },
    MoreData,
}

pub const LOGIN: u16 = 0x1F;
pub const SEARCH: u16 = 0x6F;
pub const OPEN_PLAYBACK: u16 = 0x79;

/// A request ready to be written to the DVR.
pub struct Encoded(Vec<u8>);

impl Encoded {
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

impl Request<'_> {
    pub fn encode(&self, sequence: u32) -> Encoded {
        let (kind, sub) = match self {
            Request::Login(_) => (LOGIN, 0),
            Request::Keepalive => (0x20, 0),
            Request::Search { .. } => (SEARCH, 0x65),
            Request::OpenPlayback { .. } => (OPEN_PLAYBACK, 0),
            Request::MoreData => (0x7A, 0x79),
        };
        Encoded(frame(0, kind, sub, sequence, &self.body()))
    }

    fn body(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Request::Login(login) => {
                out.extend_from_slice(&login.user);
                out.extend_from_slice(&login.password);
                out.extend_from_slice(&0u32.to_le_bytes());
                out.extend_from_slice(&0x0200_0001u32.to_le_bytes());
            }
            Request::Keepalive | Request::MoreData => {}
            Request::Search { channel, day } => {
                let last = Time::from_hms(23, 59, 59).unwrap_or(Time::MIDNIGHT);
                out.extend_from_slice(&channel.0.to_le_bytes());
                out.extend_from_slice(&time_bytes(day.midnight()));
                out.extend_from_slice(&time_bytes(day.with_time(last)));
                out.extend_from_slice(&ALL_TYPES.to_le_bytes());
                out.resize(136, 0);
            }
            Request::OpenPlayback {
                session,
                channel,
                start,
                end,
            } => {
                out.extend_from_slice(&session.0.to_le_bytes());
                out.extend_from_slice(&channel.0.to_le_bytes());
                out.extend_from_slice(&ALL_TYPES.to_le_bytes());
                out.extend_from_slice(&time_bytes(*start));
                out.extend_from_slice(&time_bytes(*end));
                out.resize(68, 0);
            }
        }
        out
    }
}

fn frame(ack: u16, kind: u16, sub: u16, sequence: u32, body: &[u8]) -> Vec<u8> {
    let mut head = Vec::with_capacity(HEADER - 2);
    for field in [ack, kind, sub] {
        head.extend_from_slice(&field.to_le_bytes());
    }
    let len = u32::try_from(body.len()).expect("bodies are at most 136 bytes");
    head.extend_from_slice(&len.to_le_bytes());
    head.extend_from_slice(&sequence.to_le_bytes());

    let mut out = vec![2, 0];
    out.extend(scramble(&head));
    out.extend(scramble(body));
    out
}

fn time_bytes(t: PrimitiveDateTime) -> [u8; 8] {
    let [y0, y1] = u16::try_from(t.year()).unwrap_or(0).to_le_bytes();
    let (month, day) = (u8::from(t.month()), t.day());
    [y0, y1, month, day, t.hour(), t.minute(), t.second(), 0]
}

fn time_at(data: &[u8], at: usize) -> Option<PrimitiveDateTime> {
    let b = data.get(at..at + 8)?;
    let year = i32::from(u16::from_le_bytes([b[0], b[1]]));
    local_time((year, b[2], b[3]), (b[4], b[5], b[6]))
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(data.get(at..at + 8)?.try_into().ok()?))
}

/// Drops up to `skip` bytes from the front, and returns whether all are gone.
fn skipped(buf: &mut BytesMut, skip: &mut usize) -> bool {
    let n = buf.len().min(*skip);
    buf.advance(n);
    *skip -= n;
    *skip == 0
}

/// A message from the DVR.
pub struct Message {
    pub ack: u16,
    pub kind: u16,
    pub sequence: u32,
    /// As received, so that messages nobody asked for cost nothing.
    /// `None` if it was too large to keep.
    body: Option<Bytes>,
    scrambled: bool,
}

impl Message {
    pub fn body(&self) -> Option<Vec<u8>> {
        let body = self.body.as_deref()?;
        Some(if self.scrambled {
            unscramble(body)
        } else {
            body.to_vec()
        })
    }
}

/// Splits received bytes into messages.
#[derive(Default)]
pub struct MessageDecoder {
    buf: BytesMut,
    skip: usize,
    /// A message whose body has not fully arrived, and the body's length.
    head: Option<(Message, usize)>,
}

impl MessageDecoder {
    pub fn buffer(&mut self) -> &mut BytesMut {
        &mut self.buf
    }

    /// Returns the next message, or `None` until more bytes arrive.
    pub fn next_message(&mut self) -> Result<Option<Message>, &'static str> {
        if !skipped(&mut self.buf, &mut self.skip) {
            return Ok(None);
        }
        if self.head.is_none() {
            if self.buf.len() < HEADER {
                return Ok(None);
            }
            let raw = self.buf.split_to(HEADER);
            // The DVR sends some replies in mode 0, which is not scrambled.
            let (scrambled, head) = match raw[0] & 3 {
                0 => (false, raw[2..].to_vec()),
                2 => (true, unscramble(&raw[2..])),
                _ => return Err("the DVR sent a message in an unknown format"),
            };
            let field = |at| u16_at(&head, at).unwrap_or(0);
            let len = u32_at(&head, 6).unwrap_or(0) as usize;
            if len > MAX_BODY {
                return Err("the DVR sent a message that is too long");
            }
            let message = Message {
                ack: field(0),
                kind: field(2),
                sequence: u32_at(&head, 10).unwrap_or(0),
                body: None,
                scrambled,
            };
            self.head = Some((message, len));
            // The extension's length is in 4-byte words in the high 6 bits.
            self.skip = usize::from(raw[0] & 0xFC);
            if !skipped(&mut self.buf, &mut self.skip) {
                return Ok(None);
            }
        }
        match self.head.take() {
            Some((message, len)) if len > MAX_KEPT_BODY => {
                self.skip = len;
                Ok(Some(message))
            }
            Some((mut message, len)) if self.buf.len() >= len => {
                message.body = Some(self.buf.split_to(len).freeze());
                Ok(Some(message))
            }
            waiting => {
                self.head = waiting;
                Ok(None)
            }
        }
    }

    /// Bytes received after the last message, which belong to what follows it.
    pub fn into_rest(self) -> BytesMut {
        self.buf
    }
}

/// Reads the session id from a login reply.
pub fn session_id(body: &[u8]) -> Option<SessionId> {
    u32_at(body, 0xA0).map(SessionId)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recording {
    pub start: PrimitiveDateTime,
    pub end: PrimitiveDateTime,
    pub size: u32,
}

/// The ack of a search that found nothing. Real failures have other codes.
const NOTHING_FOUND: u16 = 1;

/// Reads the reply to a search. Only a reply that says there are no recordings
/// gives an empty list; anything unclear is an error, because an empty day is shown
/// as certain.
pub fn search_result(reply: &Message) -> Result<Vec<Recording>, DvrError> {
    let body = reply.body().ok_or(DvrError::Garbled(
        "the DVR's list of recordings is too long",
    ))?;
    match reply.ack {
        0 => recordings(&body).map_err(DvrError::Garbled),
        NOTHING_FOUND if body.is_empty() => Ok(Vec::new()),
        code => Err(DvrError::Refused(code)),
    }
}

fn recordings(body: &[u8]) -> Result<Vec<Recording>, &'static str> {
    const RECORD: usize = 28;
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(len) = u32_at(rest, 0).map(|n| n as usize) {
        let Some(record) = rest.get(..len).filter(|r| r.len() >= RECORD) else {
            break;
        };
        rest = &rest[len..];
        if let (Some(start), Some(end), Some(size)) =
            (time_at(record, 4), time_at(record, 12), u32_at(record, 24))
        {
            if start <= end {
                out.push(Recording { start, end, size });
            }
        }
    }
    if out.is_empty() && !body.is_empty() {
        return Err("the DVR sent an unreadable list of recordings");
    }
    out.sort_by_key(|r| (r.start, r.end));
    Ok(out)
}

pub enum Packet {
    Fragment(Fragment),
    /// Something that says nothing about the video.
    Other,
    /// The end of the recording.
    End,
}

/// Part of one video frame.
pub struct Fragment {
    /// Which frame it belongs to.
    pub frame: u32,
    pub count: u16,
    pub index: u16,
    pub payload: Bytes,
}

/// Splits received bytes into playback packets.
#[derive(Default)]
pub struct PacketDecoder {
    buf: BytesMut,
    skip: usize,
    /// A fragment whose payload has not fully arrived, and the payload's length.
    head: Option<(Fragment, usize)>,
}

impl PacketDecoder {
    pub fn new(buf: BytesMut) -> Self {
        PacketDecoder {
            buf,
            ..Self::default()
        }
    }

    pub fn buffer(&mut self) -> &mut BytesMut {
        &mut self.buf
    }

    /// Returns the next packet, or `None` until more bytes arrive.
    pub fn next_packet(&mut self) -> Option<Packet> {
        loop {
            if !skipped(&mut self.buf, &mut self.skip) {
                return None;
            }
            if let Some((mut fragment, len)) = self.head.take() {
                if self.buf.len() < len {
                    self.head = Some((fragment, len));
                    return None;
                }
                fragment.payload = self.buf.split_to(len).freeze();
                return Some(Packet::Fragment(fragment));
            }
            if self.buf.len() < PACKET_HEADER {
                return None;
            }
            let h = self.buf.split_to(PACKET_HEADER);
            let count = u16_at(&h, 2)?;
            let len = usize::from(u16_at(&h, 10)?);
            self.skip = usize::from(h[0] & 0xFC);
            if count > 0 {
                let fragment = Fragment {
                    frame: u32_at(&h, 4)?,
                    count,
                    index: u16_at(&h, 8)?,
                    payload: Bytes::new(),
                };
                self.head = Some((fragment, len));
            } else if h[0] & 3 == 2 {
                // A control message, whose header is 4 bytes longer than a packet's.
                self.skip += HEADER - PACKET_HEADER;
                return Some(Packet::Other);
            } else if h[1] == 0x02 {
                return Some(Packet::End);
            } else {
                self.skip += len;
                return Some(Packet::Other);
            }
        }
    }
}

/// The most fragments that a frame of `MAX_FRAME` can need. The DVR puts 1400 bytes in
/// every fragment but a frame's last one: of 3,085 real frames none was cut otherwise,
/// and the largest had 272 fragments.
pub const MAX_FRAGMENTS: u16 = (MAX_FRAME / 1400) as u16 + 1;
const TOO_LARGE: &str = "the DVR sent a video frame that is too large";

/// Joins fragments into whole frames.
#[derive(Default)]
pub struct Assembler {
    frame: u32,
    count: u16,
    /// By index. Takes no more memory than what has arrived.
    parts: BTreeMap<u16, Box<[u8]>>,
    bytes: usize,
}

impl Assembler {
    /// Adds a fragment, and returns the joined frame once all have arrived.
    pub fn add(&mut self, f: &Fragment) -> Result<Option<Bytes>, &'static str> {
        if f.count > MAX_FRAGMENTS {
            self.clear();
            return Err(TOO_LARGE);
        }
        if f.index >= f.count {
            return Ok(None);
        }
        let restarted = f.index == 0 && self.parts.contains_key(&0);
        if restarted || (f.frame, f.count) != (self.frame, self.count) {
            self.clear();
            (self.frame, self.count) = (f.frame, f.count);
        }
        if self.parts.contains_key(&f.index) {
            return Ok(None);
        }
        self.bytes += f.payload.len();
        if self.bytes > MAX_FRAME {
            self.clear();
            return Err(TOO_LARGE);
        }
        // Copied, because a slice would keep the whole receive buffer alive.
        self.parts.insert(f.index, Box::from(&f.payload[..]));
        if self.parts.len() < usize::from(f.count) {
            return Ok(None);
        }
        let mut joined = Vec::with_capacity(self.bytes);
        for part in self.parts.values() {
            joined.extend_from_slice(part);
        }
        self.clear();
        Ok(Some(joined.into()))
    }

    fn clear(&mut self) {
        *self = Assembler::default();
    }
}

/// One H.264 picture in Annex B form.
#[derive(Clone)]
pub struct Frame {
    pub key: bool,
    /// Microseconds, as DVR local time encoded as if it were UTC.
    pub time: u64,
    pub data: Bytes,
}

impl Frame {
    /// Reads a joined frame, or returns `None` for anything that is not video.
    pub fn parse(joined: &Bytes) -> Option<Self> {
        if !joined.starts_with(b"RSFm") {
            return None;
        }
        let len = u32_at(joined, 12)? as usize;
        let marked_key = *joined.get(4)? == b'I';
        let time = u64_at(joined, 16)?;
        if joined.len().checked_sub(FRAME_HEADER)? < len {
            return None;
        }
        let data = joined.slice(FRAME_HEADER..FRAME_HEADER + len);
        if !data.starts_with(&[0, 0, 1]) && !data.starts_with(&[0, 0, 0, 1]) {
            return None;
        }
        let key = nal_units(&data)
            .find_map(|nal| match nal.first()? & 0x1F {
                5 => Some(true),
                1 => Some(false),
                _ => None,
            })
            .unwrap_or(marked_key);
        Some(Frame { key, time, data })
    }

    /// The codec string browsers need, such as `avc1.640028`, if the frame has an SPS.
    pub fn codec(&self) -> Option<String> {
        let sps = nal_units(&self.data).find(|nal| nal.first().is_some_and(|b| b & 0x1F == 7))?;
        let [profile, constraints, level] = sps.get(1..4)?.try_into().ok()?;
        Some(format!("avc1.{profile:02X}{constraints:02X}{level:02X}"))
    }
}

/// The NAL units in an Annex B stream, without their start codes.
fn nal_units(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let next_start = |from: usize| {
        let rest = data.get(from..)?;
        let at = rest.windows(3).position(|w| w == [0, 0, 1])?;
        Some(from + at + 3)
    };
    let mut start = next_start(0);
    std::iter::from_fn(move || {
        let from = start?;
        start = next_start(from);
        Some(&data[from..start.map_or(data.len(), |s| s - 3)])
    })
}

/// Scrambled replies, for the fake DVR.
#[cfg(test)]
pub fn reply(ack: u16, kind: u16, sequence: u32, body: &[u8]) -> Vec<u8> {
    frame(ack, kind, 0, sequence, body)
}

/// The same without scrambling, which the DVR uses for search replies.
#[cfg(test)]
pub fn plain_reply(ack: u16, kind: u16, sequence: u32, body: &[u8]) -> Vec<u8> {
    let scrambled = frame(ack, kind, 0, sequence, body);
    let (head, body) = (unscramble(&scrambled[2..HEADER]), body.to_vec());
    [vec![0, 0], head, body].concat()
}

#[cfg(test)]
#[path = "wire_tests.rs"]
mod tests;
