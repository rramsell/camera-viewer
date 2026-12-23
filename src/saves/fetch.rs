//! Reads a job's video from the DVR and hands it to the uploader, without ever holding
//! more than a few frames.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, Method, Request};
use bytes::Bytes;
use futures_util::future::BoxFuture;
use futures_util::{stream, FutureExt};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde::de::DeserializeOwned;
use time::{OffsetDateTime, PrimitiveDateTime};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::timeout;

use super::job::Job;
use super::{Courier, Report, Reporter, MAX_LENGTH};
use crate::dvr::clock::from_micros;
use crate::dvr::{Channel, Dvr, Frame, Recording};
use crate::problem::{Problem, Proton};
use crate::source::{frame_rate, read_opening, Place, Source};
use crate::uploader::framing::{ending, length, MAX_PART};
use crate::uploader::{Answer, Status};

/// A part ends at the first keyframe after this much. They come once a second, so the
/// rest is ample.
const SPLIT_AT: usize = MAX_PART - (16 << 20);
/// The DVR starts at a keyframe within a second of the time asked for, and goes on for
/// most of a second past the end. Measured in 12 playbacks; see the protocol notes.
const LATE_START: time::Duration = time::Duration::seconds(2);
const EARLY_END: time::Duration = time::Duration::seconds(1);
/// Frames are at most 100 ms apart. A longer time than this means some are missing.
const BREAK: u64 = 2_000_000;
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
}

/// What one part turned out to be.
struct Part {
    name: String,
    /// The time of its last frame.
    reached: u64,
    /// The recording goes on after it.
    more: bool,
}

/// What came of reading a part.
enum Fed {
    Done(Part),
    /// The uploader stopped listening. Its answer says why.
    Refused,
}

impl Fetcher {
    pub fn new(dvr: Arc<Dvr>, uploader: &str, token: &str) -> Self {
        Fetcher {
            dvr,
            uploader: uploader.to_string(),
            token: token.to_string(),
            split_at: SPLIT_AT,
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
            let part = self.send_part(&job, report).await?;
            job.reached = Some(part.reached);
            job.files.push(part.name.clone());
            report(Report::Sent {
                file: part.name,
                reached: part.reached,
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

        let path = format!("/save?rate={}", frame_rate(&opening));
        let (pieces, taken) = mpsc::channel(8);
        let body = Body::from_stream(stream::unfold(taken, async |mut taken| {
            Some((taken.recv().await?, taken))
        }));
        let feed = async {
            let fed = self.feed(job, opening, source, &pieces, report).await;
            if fed.is_err() {
                // Breaks the connection, so the uploader cannot take this for the end.
                let _ = pieces.send(Err(io::ErrorKind::Interrupted.into())).await;
            }
            drop(pieces);
            fed
        };
        let answer = self.ask::<Answer>(Method::POST, &path, body, UPLOAD);
        let (fed, answer) = tokio::join!(feed, answer);
        match (fed?, answer?) {
            (Fed::Done(part), Answer::Saved(_)) => Ok(part),
            (_, Answer::Problem(p)) => Err(p),
            (Fed::Refused, Answer::Saved(_)) => Err(Problem::Uploader),
        }
    }

    /// Sends one part, and its name only once all of it was there.
    async fn feed(
        &self,
        job: &Job,
        opening: Vec<Frame>,
        mut source: Source,
        pieces: &mpsc::Sender<io::Result<Bytes>>,
        report: Reporter<'_>,
    ) -> Result<Fed, Problem> {
        let mut opening = opening.into_iter();
        let (mut bytes, mut reached) = (0, job.reached);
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
            if gap > BREAK && !job.breaks.contains(&frame.time) {
                // If it is there again next time, that is how the recording is.
                report(Report::Break(frame.time));
                return Err(Problem::Short);
            }
            reached = Some(frame.time);
            bytes += frame.data.len();
            for piece in [length(&frame.data), frame.data] {
                if pieces.send(Ok(piece)).await.is_err() {
                    return Ok(Fed::Refused);
                }
            }
        };
        let reached = reached.ok_or(Problem::Short)?;
        let ends = from_micros(reached).ok_or(Problem::DvrFailed)?;
        if !more && ends < job.end - EARLY_END {
            return Err(Problem::Short);
        }
        let name = job.file_name(more);
        report(Report::Uploading);
        if pieces.send(Ok(ending(&name))).await.is_err() {
            return Ok(Fed::Refused);
        }
        Ok(Fed::Done(Part {
            name,
            reached,
            more,
        }))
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
