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
        let (mut bytes, mut missing, mut reached) = (0, 0, job.reached);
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
            let gap = reached.map_or(0, |last| frame.time.saturating_sub(last));
            if gap > BREAK {
                if !job.breaks.contains(&frame.time) {
                    // If it is there again next time, that is how the recording is.
                    report(Report::Break(frame.time));
                    return Err(Problem::Short);
                }
                missing += gap / 1000;
            }
            reached = Some(frame.time);
            bytes += frame.data.len();
            film.add(&frame.data).await?;
        };
        let reached = reached.ok_or(Problem::Short)?;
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
