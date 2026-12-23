//! Just enough fragmented-MP4 parsing to split ffmpeg's output into the
//! initialization segment and media fragments, and to tell which fragments
//! start with a keyframe. The bytes themselves are passed on unchanged.

use bytes::{Bytes, BytesMut};

/// Segments larger than this are treated as corrupt output rather than buffered.
/// HD keyframes are well under 1 MB.
pub const MAX_SEGMENT: usize = 8 << 20;
/// ISO/IEC 14496-12 `sample_is_non_sync_sample`.
const NON_SYNC: u32 = 0x0001_0000;

pub enum Segment {
    /// `ftyp` + `moov`: what a player needs before any fragment.
    Init(Bytes),
    /// `moof` + `mdat`, plus any other boxes ffmpeg wrote before them.
    Fragment {
        bytes: Bytes,
        key: bool,
        /// How many pictures it holds, for the statistics.
        pictures: u32,
    },
}

#[derive(Default)]
pub struct Splitter {
    buf: BytesMut,
    /// Length of the complete boxes at the front of `buf` not yet emitted.
    pending: usize,
    /// `trex` default sample flags, used when a fragment does not override them.
    default_flags: u32,
    /// Whether the last `moof` seen starts with a keyframe.
    key: bool,
    pictures: u32,
}

impl Splitter {
    /// The buffer to read ffmpeg's output into.
    pub fn buffer(&mut self) -> &mut BytesMut {
        &mut self.buf
    }

    /// Returns the next complete segment, or `None` until more data arrives.
    pub fn next_segment(&mut self) -> Result<Option<Segment>, String> {
        loop {
            let rest = &self.buf[self.pending..];
            let Some((size, kind)) = box_header(rest)? else {
                return Ok(None);
            };
            if self.pending + size > MAX_SEGMENT {
                return Err("MP4 segment is too large".into());
            }
            if rest.len() < size {
                return Ok(None);
            }
            let start = self.pending;
            self.pending += size;
            let whole = &self.buf[start..self.pending];
            match &kind {
                b"moov" => {
                    self.default_flags = trex_default_flags(whole).unwrap_or(0);
                    return Ok(Some(Segment::Init(self.take())));
                }
                b"moof" => {
                    // If the flags cannot be read, treat every fragment as a starting
                    // point so viewers still get video, as they did before sharing.
                    self.key = first_sample_is_sync(whole, self.default_flags).unwrap_or(true);
                    self.pictures = sample_count(whole).unwrap_or(0);
                }
                b"mdat" => {
                    let (key, pictures) = (self.key, self.pictures);
                    return Ok(Some(Segment::Fragment {
                        bytes: self.take(),
                        key,
                        pictures,
                    }));
                }
                _ => {}
            }
        }
    }

    fn take(&mut self) -> Bytes {
        let bytes = self.buf.split_to(self.pending).freeze();
        self.pending = 0;
        bytes
    }
}

/// Reads a box's total size and type, or `None` if the header is incomplete.
fn box_header(data: &[u8]) -> Result<Option<(usize, [u8; 4])>, String> {
    if data.len() < 8 {
        return Ok(None);
    }
    let kind: [u8; 4] = data[4..8].try_into().unwrap_or_default();
    let (size, header) = match u32_at(data, 0) {
        Some(1) => {
            if data.len() < 16 {
                return Ok(None);
            }
            (u64_at(data, 8).unwrap_or(0), 16)
        }
        Some(n) => (u64::from(n), 8),
        None => return Ok(None),
    };
    if size < header || size > MAX_SEGMENT as u64 {
        return Err(format!(
            "unexpected MP4 box {:?} of size {size}",
            String::from_utf8_lossy(&kind)
        ));
    }
    Ok(Some((usize::try_from(size).unwrap_or(usize::MAX), kind)))
}

/// Iterates over the child boxes in `data` as (type, payload).
fn children(data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut rest = data;
    std::iter::from_fn(move || {
        let (size, kind) = box_header(rest).ok()??;
        let header = if u32_at(rest, 0) == Some(1) { 16 } else { 8 };
        let whole = rest.get(..size)?;
        rest = &rest[size..];
        Some((kind, &whole[header..]))
    })
}

fn child(data: &[u8], kind: [u8; 4]) -> Option<&[u8]> {
    children(data).find(|(k, _)| *k == kind).map(|(_, p)| p)
}

/// Payload of a whole box (skipping its header).
fn payload(whole: &[u8]) -> Option<&[u8]> {
    children(whole).next().map(|(_, p)| p)
}

fn trex_default_flags(moov: &[u8]) -> Option<u32> {
    let trex = child(child(payload(moov)?, *b"mvex")?, *b"trex")?;
    u32_at(trex, 20)
}

/// Whether the first sample of the (first track's) fragment is a sync sample.
fn first_sample_is_sync(moof: &[u8], trex_flags: u32) -> Option<bool> {
    let traf = child(payload(moof)?, *b"traf")?;

    let tfhd = child(traf, *b"tfhd")?;
    let tfhd_flags = u32_at(tfhd, 0)? & 0x00FF_FFFF;
    let mut at = 8;
    for (bit, len) in [(0x01, 8), (0x02, 4), (0x08, 4), (0x10, 4)] {
        if tfhd_flags & bit != 0 {
            at += len;
        }
    }
    let default_flags = if tfhd_flags & 0x20 != 0 {
        u32_at(tfhd, at)?
    } else {
        trex_flags
    };

    let trun = child(traf, *b"trun")?;
    let trun_flags = u32_at(trun, 0)? & 0x00FF_FFFF;
    let mut at = 8;
    if trun_flags & 0x001 != 0 {
        at += 4;
    }
    let flags = if trun_flags & 0x004 != 0 {
        u32_at(trun, at)?
    } else if trun_flags & 0x400 != 0 {
        for bit in [0x100, 0x200] {
            if trun_flags & bit != 0 {
                at += 4;
            }
        }
        u32_at(trun, at)?
    } else {
        default_flags
    };
    Some(flags & NON_SYNC == 0)
}

/// The number of samples in the (first track's) fragment.
fn sample_count(moof: &[u8]) -> Option<u32> {
    let trun = child(child(payload(moof)?, *b"traf")?, *b"trun")?;
    u32_at(trun, 4)
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(data.get(at..at + 8)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mp4_box(kind: [u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = u32::try_from(body.len() + 8)
            .unwrap()
            .to_be_bytes()
            .to_vec();
        out.extend_from_slice(&kind);
        out.extend_from_slice(body);
        out
    }

    fn full_box(kind: [u8; 4], flags: u32, body: &[u8]) -> Vec<u8> {
        let mut b = flags.to_be_bytes().to_vec();
        b.extend_from_slice(body);
        mp4_box(kind, &b)
    }

    fn be(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    fn moov(trex_flags: u32) -> Vec<u8> {
        let trex = full_box(*b"trex", 0, &be(&[1, 1, 0, 0, trex_flags]));
        mp4_box(
            *b"moov",
            &[mp4_box(*b"mvhd", &[0; 8]), mp4_box(*b"mvex", &trex)].concat(),
        )
    }

    /// A `moof` whose first sample's flags come from the given place.
    fn moof(
        tfhd_default: Option<u32>,
        trun_first: Option<u32>,
        per_sample: Option<u32>,
    ) -> Vec<u8> {
        let mut tfhd_flags = 0x02_0000; // default-base-is-moof
        let mut tfhd_body = be(&[1]);
        if let Some(f) = tfhd_default {
            tfhd_flags |= 0x20;
            tfhd_body.extend(be(&[f]));
        }
        let mut trun_flags = 0x001; // data offset
        let mut trun_body = be(&[1, 0]);
        if let Some(f) = trun_first {
            trun_flags |= 0x004;
            trun_body.extend(be(&[f]));
        }
        if let Some(f) = per_sample {
            trun_flags |= 0x100 | 0x200 | 0x400;
            trun_body.extend(be(&[3000, 1234, f]));
        }
        let traf = [
            full_box(*b"tfhd", tfhd_flags, &tfhd_body),
            full_box(*b"tfdt", 0, &be(&[0])),
            full_box(*b"trun", trun_flags, &trun_body),
        ]
        .concat();
        mp4_box(
            *b"moof",
            &[full_box(*b"mfhd", 0, &be(&[1])), mp4_box(*b"traf", &traf)].concat(),
        )
    }

    const SYNC: u32 = 0x0200_0000;
    const NOT_SYNC: u32 = 0x0101_0000;

    fn segments(stream: &[u8], chunk: usize) -> Vec<(bool, Option<bool>, usize)> {
        let mut s = Splitter::default();
        let mut out = Vec::new();
        for piece in stream.chunks(chunk) {
            s.buffer().extend_from_slice(piece);
            while let Some(seg) = s.next_segment().unwrap() {
                out.push(match seg {
                    Segment::Init(b) => (true, None, b.len()),
                    Segment::Fragment {
                        bytes,
                        key,
                        pictures,
                    } => {
                        assert!(pictures <= 1);
                        (false, Some(key), bytes.len())
                    }
                });
            }
        }
        out
    }

    #[test]
    fn splits_init_and_fragments_and_finds_keyframes() {
        let ftyp = mp4_box(*b"ftyp", b"isom\0\0\0\0");
        let init = [ftyp, moov(NOT_SYNC)].concat();
        let key = [moof(None, Some(SYNC), None), mp4_box(*b"mdat", &[1; 500])].concat();
        let delta = [moof(None, None, None), mp4_box(*b"mdat", &[2; 300])].concat();
        let stream = [init.clone(), key.clone(), delta.clone(), key.clone()].concat();

        for chunk in [1, 7, 64, stream.len()] {
            assert_eq!(
                segments(&stream, chunk),
                [
                    (true, None, init.len()),
                    (false, Some(true), key.len()),
                    (false, Some(false), delta.len()),
                    (false, Some(true), key.len()),
                ],
                "read in chunks of {chunk}"
            );
        }
    }

    #[test]
    fn pictures_are_counted() {
        let one = moof(None, Some(SYNC), None);
        assert_eq!(sample_count(&one), Some(1));
        assert_eq!(sample_count(&one[..one.len() - 20]), None);
        assert_eq!(sample_count(&mp4_box(*b"moof", b"")), None);
    }

    #[test]
    fn output_bytes_are_unchanged() {
        let stream = [
            mp4_box(*b"ftyp", b"isom"),
            moov(0),
            mp4_box(*b"free", b"xx"),
            moof(None, Some(SYNC), None),
            mp4_box(*b"mdat", b"video"),
        ]
        .concat();
        let mut s = Splitter::default();
        s.buffer().extend_from_slice(&stream);
        let mut joined = Vec::new();
        while let Some(seg) = s.next_segment().unwrap() {
            match seg {
                Segment::Init(b) | Segment::Fragment { bytes: b, .. } => {
                    joined.extend_from_slice(&b);
                }
            }
        }
        assert_eq!(joined, stream);
    }

    #[test]
    fn sample_flags_sources() {
        // trun first-sample flags win over everything else.
        assert_eq!(
            first_sample_is_sync(&moof(Some(NOT_SYNC), Some(SYNC), None), NOT_SYNC),
            Some(true)
        );
        // Per-sample flags.
        assert_eq!(
            first_sample_is_sync(&moof(None, None, Some(NOT_SYNC)), SYNC),
            Some(false)
        );
        assert_eq!(
            first_sample_is_sync(&moof(None, None, Some(SYNC)), NOT_SYNC),
            Some(true)
        );
        // tfhd default, then trex default.
        assert_eq!(
            first_sample_is_sync(&moof(Some(SYNC), None, None), NOT_SYNC),
            Some(true)
        );
        assert_eq!(
            first_sample_is_sync(&moof(None, None, None), NOT_SYNC),
            Some(false)
        );
        assert_eq!(
            first_sample_is_sync(&moof(None, None, None), SYNC),
            Some(true)
        );
        assert_eq!(trex_default_flags(&moov(0x1234_5678)), Some(0x1234_5678));
    }

    #[test]
    fn unreadable_moof_counts_as_keyframe() {
        let stream = [mp4_box(*b"moof", b"junk"), mp4_box(*b"mdat", b"x")].concat();
        assert_eq!(
            segments(&stream, stream.len()),
            [(false, Some(true), stream.len())]
        );
    }

    #[test]
    fn large_size_boxes() {
        let mut big = 1u32.to_be_bytes().to_vec();
        big.extend_from_slice(b"mdat");
        big.extend_from_slice(&(16u64 + 3).to_be_bytes());
        big.extend_from_slice(b"abc");
        let stream = [moof(None, Some(SYNC), None), big].concat();
        assert_eq!(segments(&stream, 5), [(false, Some(true), stream.len())]);
    }

    #[test]
    fn small_boxes_cannot_add_up_past_the_limit() {
        let mut s = Splitter::default();
        let filler = mp4_box(*b"free", &vec![0; MAX_SEGMENT / 4]);
        for _ in 0..3 {
            s.buffer().extend_from_slice(&filler);
            assert!(matches!(s.next_segment(), Ok(None)));
        }
        s.buffer().extend_from_slice(&filler);
        assert!(s.next_segment().is_err());
    }

    #[test]
    fn rejects_corrupt_sizes() {
        let mut s = Splitter::default();
        s.buffer()
            .extend_from_slice(&[0, 0, 0, 4, b'm', b'd', b'a', b't']);
        assert!(s.next_segment().is_err());
        let mut s = Splitter::default();
        s.buffer()
            .extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, b'm', b'd', b'a', b't']);
        assert!(s.next_segment().is_err());
    }
}
