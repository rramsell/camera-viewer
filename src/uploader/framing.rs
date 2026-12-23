//! How video travels from the viewer to the uploader: pieces with their length before
//! them, then a zero and the name to save it under. The name comes last because only
//! then is it known whether more parts follow. A connection that breaks has no name at
//! its end, so half a video can never be taken for a whole one.

use bytes::{Buf, Bytes, BytesMut};

/// The most video in one upload.
pub const MAX_PART: usize = 256 << 20;
const MAX_NAME: usize = 150;

pub fn length(piece: &Bytes) -> Bytes {
    let len = u32::try_from(piece.len()).unwrap_or(u32::MAX);
    Bytes::copy_from_slice(&len.to_be_bytes())
}

pub fn ending(name: &str) -> Bytes {
    [&[0; 4], name.as_bytes()].concat().into()
}

/// Whether a name can only ever be one plain file, to a program, to ffmpeg and to
/// Proton's tool alike.
pub fn safe_name(name: &str) -> bool {
    let stem = name.strip_suffix(".mp4").unwrap_or("");
    let plain = |c: u8| c.is_ascii_alphanumeric() || c == b'-' || c == b'_';
    name.len() <= MAX_NAME
        && stem.bytes().all(plain)
        && stem.as_bytes().first().is_some_and(u8::is_ascii_digit)
}

/// Takes the video and the name apart again. Holds no more than it is given at once.
#[derive(Default)]
pub struct Unframer {
    /// What is left of the piece being read.
    left: usize,
    total: usize,
    /// A length that has not wholly arrived, or the name.
    held: BytesMut,
    ended: bool,
}

impl Unframer {
    /// Takes what has arrived and passes on the video in it.
    pub fn take(&mut self, mut data: Bytes, video: &mut Vec<Bytes>) -> Result<(), &'static str> {
        while !data.is_empty() {
            if self.left > 0 {
                let piece = data.split_to(self.left.min(data.len()));
                self.left -= piece.len();
                video.push(piece);
                continue;
            }
            let wanted = if self.ended { MAX_NAME + 1 } else { 4 };
            let part = data.split_to((wanted - self.held.len()).min(data.len()));
            self.held.extend_from_slice(&part);
            if self.ended {
                if self.held.len() > MAX_NAME {
                    return Err("the name is too long");
                }
            } else if self.held.len() == 4 {
                self.left = self.held.get_u32() as usize;
                self.held.clear();
                self.ended = self.left == 0;
                self.total = self.total.saturating_add(self.left);
                if self.total > MAX_PART {
                    return Err("there is too much video");
                }
            }
        }
        Ok(())
    }

    /// The name, once everything has arrived.
    pub fn name(&self) -> Option<&str> {
        let name = std::str::from_utf8(&self.held).ok()?;
        (self.ended && safe_name(name)).then_some(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dvr::testing::Random;

    const NAME: &str = "2026-12-10_08-00-00_Front-door_0a1b2c3d.mp4";

    fn sent(pieces: &[&[u8]], name: &str) -> Vec<u8> {
        let pieces = pieces.iter().map(|p| Bytes::copy_from_slice(p));
        let mut out: Vec<u8> = pieces.flat_map(|p| [length(&p), p].concat()).collect();
        out.extend(ending(name));
        out
    }

    #[test]
    fn comes_apart_as_it_was_put_together_however_it_arrives() {
        let pieces: [&[u8]; 3] = [b"first", &[7; 9000], b"x"];
        let all = sent(&pieces, NAME);
        for seed in 0..50 {
            let (mut u, mut video) = (Unframer::default(), Vec::new());
            Random::new(seed).in_pieces(&all, |data| {
                assert!(video.is_empty() || u.name().is_none());
                u.take(Bytes::copy_from_slice(data), &mut video).unwrap();
            });
            assert_eq!(video.concat(), pieces.concat());
            assert_eq!(u.name(), Some(NAME));
        }
    }

    #[test]
    fn anything_cut_short_has_no_name() {
        let all = sent(&[b"some", b"video"], NAME);
        for end in 0..all.len() {
            let mut u = Unframer::default();
            u.take(all[..end].to_vec().into(), &mut Vec::new()).unwrap();
            assert_eq!(u.name(), None, "{end} bytes");
        }
    }

    #[test]
    fn too_much_is_refused_before_it_arrives() {
        let mut u = Unframer::default();
        let huge = Bytes::copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(u.take(huge, &mut Vec::new()).is_err());
        let mut u = Unframer::default();
        let long = sent(&[], &"1".repeat(5000));
        assert!(u.take(long.into(), &mut Vec::new()).is_err());
    }

    #[test]
    fn random_bytes_do_no_harm() {
        let mut random = Random::new(3);
        for _ in 0..500 {
            let mut u = Unframer::default();
            let len = random.below(400);
            let _ = u.take(random.bytes(len).into(), &mut Vec::new());
            assert!(u.held.len() <= MAX_NAME + 1);
            assert_eq!(u.name(), None);
        }
    }

    #[test]
    fn names_that_could_mean_something_else_are_refused() {
        assert!(safe_name(NAME));
        for bad in [
            "",
            ".mp4",
            "-rf.mp4",
            "--help.mp4",
            "a.mp4",
            "1.mov",
            "1/2.mp4",
            "1\\2.mp4",
            "../1.mp4",
            "1..mp4",
            "1 2.mp4",
            "1\n.mp4",
            "1\0.mp4",
            "1$(id).mp4",
            "1:2.mp4",
            "é1.mp4",
            "1é.mp4",
        ] {
            assert!(!safe_name(bad), "{bad:?}");
        }
    }
}
