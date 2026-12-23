//! Reads a job's video from the DVR, makes files of it in memory, and hands those to the
//! uploader.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, Method, Request};
use bytes::BytesMut;
use futures_util::future::BoxFuture;
use futures_util::{stream, FutureExt};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde::de::DeserializeOwned;
use time::{OffsetDateTime, PrimitiveDateTime};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::time::timeout;

use super::film::Film;
use super::job::Job;
use super::{Courier, Report, Reporter, MAX_LENGTH};
use crate::dvr::clock::from_micros;
use crate::dvr::{Channel, Dvr, Frame, Recording};
use crate::problem::{Problem, Proton};
use crate::source::{frame_rate, read_opening, Place, Source};
use crate::spool::{empty, Spool};
use crate::uploader::framing::{ending, length, MAX_PART};
use crate::uploader::{Answer, Status};

/// A part ends at the first keyframe after this much. They come once a second, so the
/// rest is ample.
const SPLIT_AT: usize = MAX_PART - (16 << 20);
/// The longest save takes two at what the cameras send now. This is enough at five times
/// as much.
const MAX_PARTS: usize = 10;
/// The DVR starts at a keyframe within a second of the time asked for, and goes on for
/// most of a second past the end. Measured in 12 playbacks; see the protocol notes.
const LATE_START: time::Duration = time::Duration::seconds(2);
const EARLY_END: time::Duration = time::Duration::seconds(1);
/// Frames are at most 100 ms apart. A longer time than this means some are missing.
const BREAK: u64 = 2_000_000;
/// So does this, but a few of them are only a stutter. Together they count from `STUTTER`.
const SPARSE: u64 = 250_000;
const STUTTER: u64 = 1_000_000;
/// A file is handed over in pieces of this size.
const PIECE: usize = 64 << 10;
const CONNECT: Duration = Duration::from_secs(5);
const STATUS: Duration = Duration::from_secs(4 * 60);
/// More than the uploader allows itself for the largest part.
const UPLOAD: Duration = Duration::from_secs(3 * 3600);

pub struct Fetcher {
    pub dvr: Arc<Dvr>,
    /// Host and port of the uploader.
    pub uploader: String,
    pub token: String,
    /// More than `SPLIT_AT` only in tests that need no split.
    pub split_at: usize,
    /// A folder in memory for the file being made.
    spool: PathBuf,
}

/// Adds up the time without video, from the times of the frames alone: a rate measured
/// at the start would be wrong if frames are missing there too.
#[derive(Default)]
pub struct Gaps {
    /// The time of the last frame.
    pub reached: Option<u64>,
    long: u64,
    short: u64,
}

impl Gaps {
    /// Takes the time of the next frame. Fails if there is a gap before it that counts and
    /// is not one of the `known` ones.
    pub fn next(&mut self, time: u64, known: &[u64]) -> Result<(), u64> {
        let gap = self.reached.map_or(0, |last| time.saturating_sub(last));
        self.reached = Some(time);
        let counted = self.short > STUTTER;
        if gap > BREAK {
            self.long += gap;
        } else if gap > SPARSE {
            self.short += gap;
        }
        let new = gap > BREAK || (!counted && self.short > STUTTER);
        if new && !known.contains(&time) {
            return Err(time);
        }
        Ok(())
    }

    /// In milliseconds.
    pub fn missing(&self) -> u64 {
        let short = if self.short > STUTTER { self.short } else { 0 };
        (self.long + short) / 1000
    }
}

/// What one part turned out to be.
struct Part {
    name: String,
    /// The time of its last frame.
    reached: u64,
    /// What breaks in the recording leave out of it, in milliseconds.
    missing: u64,
    /// The recording goes on after it.
    more: bool,
}

impl Fetcher {
    pub fn new(dvr: Arc<Dvr>, uploader: &str, token: &str, spool: &Path) -> Self {
        // In case an earlier run was killed.
        empty(spool);
        Fetcher {
            dvr,
            uploader: uploader.to_string(),
            token: token.to_string(),
            split_at: SPLIT_AT,
            spool: spool.to_path_buf(),
        }
    }

    /// One request on a connection of its own, which closes if this is dropped.
    async fn ask<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Body,
        limit: Duration,
    ) -> Result<T, Problem> {
        let gone = |_| Problem::Uploader;
        let connecting = timeout(CONNECT, TcpStream::connect(&self.uploader)).await;
        let stream = connecting.map_err(|_| Problem::Uploader)?;
        let stream = TokioIo::new(stream.map_err(|_| Problem::Uploader)?);
        let (mut sender, connection) = http1::handshake(stream).await.map_err(gone)?;
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "uploader")
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .body(body)
            .map_err(|_| Problem::Uploader)?;
        let answer = async move {
            let reply = sender.send_request(request).await.map_err(gone)?;
            if !reply.status().is_success() {
                eprintln!("saves: the uploader answered {}", reply.status());
                return Err(Problem::Uploader);
            }
            let body = axum::body::to_bytes(Body::new(reply.into_body()), 4096).await;
            let body = body.map_err(|_| Problem::Uploader)?;
            serde_json::from_slice(&body).map_err(|_| Problem::Uploader)
        };
        let exchange = async {
            let mut answer = std::pin::pin!(answer);
            tokio::select! {
                answer = &mut answer => answer,
                // Whatever arrived before it closed is still to be read.
                _ = connection => answer.await,
            }
        };
        let answered = timeout(limit, exchange).await;
        answered.unwrap_or(Err(Problem::Timeout))
    }

    async fn status(&self) -> Proton {
        let status = self.ask::<Status>(Method::GET, "/status", Body::empty(), STATUS);
        status.await.map_or(Proton::Unreachable, |s| s.proton)
    }

    async fn deliver(&self, mut job: Job, report: Reporter<'_>) -> Result<(), Problem> {
        report(Report::Fetching);
        // Better to find out before fetching than after.
        match self.status().await {
            Proton::SignedOut => return Err(Problem::SignedOut),
            Proton::Unreachable => return Err(Problem::Uploader),
            _ => {}
        }
        self.settle(&mut job, report).await?;
        loop {
            if job.files.len() >= MAX_PARTS {
                return Err(Problem::TooMuch);
            }
            let part = self.send_part(&job, report).await?;
            job.reached = Some(part.reached);
            job.missing += part.missing;
            job.files.push(part.name.clone());
            report(Report::Sent {
                file: part.name,
                reached: part.reached,
                missing: part.missing,
            });
            if !part.more {
                return Ok(());
            }
            report(Report::Fetching);
        }
    }

    /// Makes sure that the DVR still has the recording and has finished writing it.
    async fn settle(&self, job: &mut Job, report: Reporter<'_>) -> Result<(), Problem> {
        let channel = Channel::of_camera(job.camera).ok_or(Problem::Gone)?;
        // Asked anew, because the day may have changed since the page saw it.
        let day = self.dvr.search(channel, job.start.date()).await?;
        let holds = |r: &&Recording| r.start <= job.start && job.end <= r.end;
        let recording = day.iter().find(holds).ok_or(Problem::Gone)?;
        let newest = day.iter().all(|r| r.start <= recording.start);
        if !newest || !may_be_now(recording.end, OffsetDateTime::now_utc()) {
            return Ok(());
        }
        if job.seen_end != Some(recording.end) {
            report(Report::Growing(recording.end));
            return Err(Problem::Growing);
        }
        if job.whole && recording.end > job.end {
            job.end = recording.end.min(job.start + MAX_LENGTH);
            report(Report::Longer(job.end));
        }
        Ok(())
    }

    async fn send_part(&self, job: &Job, report: Reporter<'_>) -> Result<Part, Problem> {
        let channel = Channel::of_camera(job.camera).ok_or(Problem::Gone)?;
        let source = Source::new(self.dvr.clone(), Place::Save, channel, job.start, job.end);
        let mut source = source.after(job.reached);
        let opening = read_opening(&mut source).await?;
        let first = opening.first().ok_or(Problem::Short)?;
        let begins = from_micros(first.time).ok_or(Problem::DvrFailed)?;
        if job.reached.is_none() && begins > job.start + LATE_START {
            return Err(Problem::Short);
        }

        let spool = Spool::new(&self.spool);
        let film = Film::start(spool.0, frame_rate(&opening))?;
        // The DVR is let go before the upload begins.
        let (part, file) = self.make_file(job, opening, source, film, report).await?;
        report(Report::Uploading);
        self.upload(&file, &part.name).await?;
        Ok(part)
    }

    /// Makes the file of one part.
    async fn make_file(
        &self,
        job: &Job,
        opening: Vec<Frame>,
        mut source: Source,
        mut film: Film,
        report: Reporter<'_>,
    ) -> Result<(Part, PathBuf), Problem> {
        let mut opening = opening.into_iter();
        let mut bytes = 0;
        let mut gaps = Gaps {
            reached: job.reached,
            ..Gaps::default()
        };
        let more = loop {
            let frame = match opening.next() {
                Some(frame) => frame,
                None => match source.frame().await? {
                    Some(frame) => frame,
                    None => break false,
                },
            };
            if frame.key && bytes >= self.split_at {
                break true;
            }
            if let Err(at) = gaps.next(frame.time, &job.breaks) {
                // If it is there again next time, that is how the recording is.
                report(Report::Break(at));
                return Err(Problem::Short);
            }
            bytes += frame.data.len();
            film.add(&frame.data).await?;
        };
        let missing = gaps.missing();
        let reached = gaps.reached.ok_or(Problem::Short)?;
        let ends = from_micros(reached).ok_or(Problem::DvrFailed)?;
        if !more && ends < job.end - EARLY_END {
            return Err(Problem::Short);
        }
        let length = (job.end - job.start).whole_milliseconds().unsigned_abs();
        if u128::from(job.missing + missing) * 2 > length {
            // Hardly worth calling saved. The DVR may do better another time.
            return Err(Problem::Short);
        }
        let part = Part {
            name: job.file_name(more),
            reached,
            missing,
            more,
        };
        Ok((part, film.finish().await?))
    }

    async fn upload(&self, file: &Path, name: &str) -> Result<(), Problem> {
        let file = tokio::fs::File::open(file).await.map_err(|e| {
            eprintln!("could not read the file: {e}");
            Problem::Processing
        })?;
        // If reading fails the connection breaks, so the uploader cannot take what it has
        // for all of it.
        let end = ending(name);
        let pieces = stream::try_unfold(Some(file), move |file| {
            let end = end.clone();
            async move {
                let Some(mut file) = file else {
                    return Ok::<_, io::Error>(None);
                };
                let mut piece = BytesMut::with_capacity(PIECE);
                if file.read_buf(&mut piece).await? == 0 {
                    return Ok(Some((end, None)));
                }
                let piece = piece.freeze();
                let piece = [length(&piece), piece].concat();
                Ok(Some((piece.into(), Some(file))))
            }
        });
        let body = Body::from_stream(pieces);
        let answer = self.ask::<Answer>(Method::POST, "/save", body, UPLOAD);
        match answer.await? {
            Answer::Saved(_) => Ok(()),
            Answer::Problem(p) => Err(p),
        }
    }
}

/// Whether this can be the present where the DVR is. It does not say its time zone.
fn may_be_now(t: PrimitiveDateTime, now: OffsetDateTime) -> bool {
    let utc = PrimitiveDateTime::new(now.date(), now.time());
    let slack = time::Duration::hours(1);
    let earliest = utc - time::Duration::hours(12) - slack;
    let latest = utc + time::Duration::hours(14) + slack;
    (earliest..=latest).contains(&t)
}

impl Courier for Fetcher {
    fn deliver<'a>(&'a self, job: Job, report: Reporter<'a>) -> BoxFuture<'a, Result<(), Problem>> {
        self.deliver(job, report).boxed()
    }

    fn proton(&self) -> BoxFuture<'_, Proton> {
        self.status().boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dvr::fake::at;

    #[test]
    fn many_short_gaps_add_up_and_normal_frames_never_do() {
        // Milliseconds between the frames of a part, over and over, for a minute.
        let count = |gaps: &[u64]| {
            let (mut sum, mut time) = (Gaps::default(), 1_800_000_000_000_000);
            for gap in gaps.iter().cycle() {
                if time >= 1_800_000_060_000_000 {
                    break;
                }
                let _ = sum.next(time, &[]);
                time += gap * 1000;
            }
            sum.missing()
        };
        for normal in [&[33][..], &[33, 66, 100, 66], &[100], &[66, 67]] {
            assert_eq!(count(normal), 0, "{normal:?}");
        }
        assert_eq!(count(&[2000]), 58_000);
        assert_eq!(count(&[500]), 59_500);
        // Half a second lost in every one, however dense the rest is.
        let half: Vec<u64> = [vec![500], vec![50; 10]].concat();
        assert!((29_000..=30_000).contains(&count(&half)));
        // Three stutters in a minute are not worth a word.
        let stutter: Vec<u64> = [vec![300], vec![66; 300]].concat();
        assert_eq!(count(&stutter), 0);
    }

    #[test]
    fn only_recordings_that_may_be_from_now_are_waited_for() {
        let now = at("2026-12-10T12:00:00").assume_utc();
        for (t, want) in [
            ("2026-12-10T12:00:00", true),
            ("2026-12-10T00:00:00", true),
            ("2026-12-11T02:00:00", true),
            ("2026-12-09T22:00:00", false),
            ("2026-12-11T04:00:00", false),
        ] {
            assert_eq!(may_be_now(at(t), now), want, "{t}");
        }
    }
}
