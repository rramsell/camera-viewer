//! Frames of one range of a recording, for playing or for saving.

use std::sync::Arc;
use std::time::Duration;

use time::PrimitiveDateTime;
use tokio::time::{timeout, Instant};

use crate::dvr::clock::from_micros;
use crate::dvr::{Channel, Dvr, DvrError, Frame, Playback, Slot, MAX_FRAME};

/// How far before the last frame to reopen a recording. The DVR starts at the first
/// keyframe after the time asked for, and they are a second apart.
const REOPEN_BEFORE: time::Duration = time::Duration::seconds(2);
/// Frames used to measure the frame rate. Their times are rounded to about 33 ms,
/// which over 16 gaps is just little enough to tell 15 a second from 14 or 16.
const RATE_FRAMES: usize = 17;
/// Used only for a recording too short to measure.
const FALLBACK_RATE: u32 = 15;

/// The DVR goes on for up to 0.99 s past the end asked for. What comes later than this
/// was not asked for.
const PAST_END: time::Duration = time::Duration::seconds(2);
/// More than any camera sends: five times what these do, and eight times as many frames.
const MOST_BYTES: u64 = 2_500_000; // a second
const MOST_FRAMES: u64 = 120; // a second

/// What is left of what reading a range may take, so that nothing that the DVR sends can
/// keep it going for ever.
struct Budget {
    bytes: u64,
    frames: u64,
    /// Spent only while waiting for the DVR. It normally sends several times faster than
    /// the video plays, so half as fast is a failure.
    time: Duration,
}

impl Budget {
    fn new(length: time::Duration, frame: Duration) -> Self {
        let seconds = length.whole_seconds().unsigned_abs();
        // Some more, for frames that are read again after a connection was lost.
        let ample = seconds + 20;
        Budget {
            bytes: ample * MOST_BYTES,
            frames: ample * MOST_FRAMES,
            time: Duration::from_secs(seconds * 2) + frame * 2,
        }
    }

    fn spend(&mut self, frame: &Frame) -> Result<(), DvrError> {
        let bytes = self.bytes.checked_sub(frame.data.len() as u64);
        let frames = self.frames.checked_sub(1);
        (self.bytes, self.frames) = bytes.zip(frames).ok_or(DvrError::TooMuch)?;
        Ok(())
    }
}

/// Whose share of the DVR's playbacks to use.
#[derive(Clone, Copy)]
pub enum Place {
    Viewer,
    Save,
}

/// A range of a recording, read through as many DVR connections as it takes.
pub struct Source {
    pub dvr: Arc<Dvr>,
    place: Place,
    channel: Channel,
    /// Where to open the DVR's recording next.
    next: PrimitiveDateTime,
    end: PrimitiveDateTime,
    /// The end was reached.
    ended: bool,
    budget: Budget,
    /// The DVR's time of the last frame read, in microseconds.
    last: Option<u64>,
    /// Held while the DVR is being read, and given back during a long pause.
    slot: Option<Slot>,
    pub open: Option<Playback>,
}

impl Source {
    pub fn new(
        dvr: Arc<Dvr>,
        place: Place,
        channel: Channel,
        start: PrimitiveDateTime,
        end: PrimitiveDateTime,
    ) -> Self {
        Source {
            budget: Budget::new(end - start, dvr.timing.frame),
            ended: false,
            dvr,
            place,
            channel,
            next: start,
            end,
            last: None,
            slot: None,
            open: None,
        }
    }

    /// Starts after the frame with this time, which was read earlier.
    pub fn after(mut self, last: Option<u64>) -> Self {
        self.last = last;
        self.close();
        self
    }

    /// The next frame, or `None` at the end. If the DVR drops the connection, tries
    /// once more from where it was.
    pub async fn frame(&mut self) -> Result<Option<Frame>, DvrError> {
        if self.ended {
            return Ok(None);
        }
        let started = Instant::now();
        let limit = self.dvr.timing.frame.min(self.budget.time);
        let result = timeout(limit, self.next_frame()).await;
        self.budget.time = self.budget.time.saturating_sub(started.elapsed());
        let frame = result.unwrap_or(Err(DvrError::Lost))?;
        let last = self.end + PAST_END;
        let late = |f: &Frame| from_micros(f.time).is_none_or(|t| t > last);
        self.ended = frame.as_ref().is_none_or(late);
        Ok(frame.filter(|_| !self.ended))
    }

    async fn next_frame(&mut self) -> Result<Option<Frame>, DvrError> {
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
            let frame = playback.next_frame().await?;
            frame.iter().try_for_each(|f| self.budget.spend(f))?;
            return Ok(frame);
        }
        let slot = match &mut self.slot {
            Some(slot) => slot,
            none => none.insert(match self.place {
                Place::Viewer => self.dvr.viewer_slot().await?,
                Place::Save => self.dvr.save_slot().await?,
            }),
        };
        let playback = self.dvr.play(slot, self.channel, self.next, self.end);
        let playback = self.open.insert(playback.await?);
        // After reopening, the first frames have been seen before. They are the same
        // every time, so the rest follow on exactly.
        loop {
            let frame = playback.next_frame().await?;
            frame.iter().try_for_each(|f| self.budget.spend(f))?;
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
    pub fn release(&mut self) {
        self.close();
        self.slot = None;
    }
}

/// Reads enough frames to measure the frame rate, starting at a keyframe.
pub async fn read_opening(source: &mut Source) -> Result<Vec<Frame>, DvrError> {
    let opening = timeout(source.dvr.timing.frame, opening(source)).await;
    opening.unwrap_or(Err(DvrError::Lost))
}

async fn opening(source: &mut Source) -> Result<Vec<Frame>, DvrError> {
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
pub fn frame_rate(frames: &[Frame]) -> u32 {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(times: &[u64]) -> Vec<Frame> {
        let frame = |&ms: &u64| Frame {
            key: false,
            time: 1_800_000_000_000_000 + ms * 1000,
            data: bytes::Bytes::new(),
        };
        times.iter().map(frame).collect()
    }

    #[test]
    fn frame_rate_is_measured_despite_uneven_times() {
        // The spacing a real DVR gives at 15 frames a second.
        for skip in 0..4 {
            let gaps = [33u64, 66, 100, 66].iter().cycle().skip(skip);
            let uneven: Vec<u64> = gaps
                .take(RATE_FRAMES)
                .scan(0, |t, gap| {
                    *t += gap;
                    Some(*t)
                })
                .collect();
            assert_eq!(frame_rate(&frames(&uneven)), 15);
        }
        assert_eq!(frame_rate(&frames(&[0, 40, 80, 120])), 25);
        assert_eq!(frame_rate(&frames(&[0, 40, 80, 9000, 9040])), 25, "a break");
        assert_eq!(frame_rate(&frames(&[0, 1000, 2000])), 1);
        for unmeasurable in [&[][..], &[5], &[5, 5], &[9, 5]] {
            assert_eq!(frame_rate(&frames(unmeasurable)), FALLBACK_RATE);
        }
    }
}
