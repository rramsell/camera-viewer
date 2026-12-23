//! Read-only checks against the real DVR named in `.env`. Ignored by default; run
//! one at a time, because each logs in once:
//!
//! `cargo test live_smoke -- --ignored --nocapture`
//!
//! They print counts and timings only, never footage, names or credentials.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use time::PrimitiveDateTime;
use tokio::time::Instant;

use super::*;
use crate::config::Config;

/// The client and cameras from `.env`, or a panic that says only which key is missing.
pub fn real() -> (Arc<Dvr>, Vec<u32>) {
    let env = crate::setup::read_env(concat!(env!("CARGO_MANIFEST_DIR"), "/.env"));
    for key in ["DVR_HOST", "DVR_USER", "DVR_PASS"] {
        assert!(env.contains_key(key), "{key} is not in .env");
    }
    let cfg = Config::from_lookup(|k| env.get(k).cloned());
    // A failure must end the run rather than lead to a second login.
    let timing = Timing {
        login_spacing: Duration::from_secs(3600),
        ..Timing::default()
    };
    let dvr = Dvr::new(
        &cfg.dvr_host,
        cfg.dvr_port,
        &cfg.dvr_user,
        &cfg.dvr_pass,
        timing,
    );
    (dvr, cfg.cameras)
}

/// Recent recordings, newest first, with their camera.
async fn recent(dvr: &Arc<Dvr>, cameras: &[u32], days: i64) -> Vec<(u32, Recording)> {
    let today = time::OffsetDateTime::now_utc().date();
    let (mut found, mut times) = (Vec::new(), Vec::new());
    for back in -1..days {
        for &cam in cameras {
            let started = Instant::now();
            let list = dvr
                .search(
                    Channel::of_camera(cam).unwrap(),
                    today - time::Duration::days(back),
                )
                .await
                .unwrap_or_else(|e| panic!("search failed: {e}"));
            times.push(started.elapsed().as_millis());
            println!("day -{back} camera {cam}: {} recordings", list.len());
            found.extend(list.into_iter().map(|r| (cam, r)));
        }
    }
    times.sort_unstable();
    println!(
        "{} searches: median {} ms, worst {} ms",
        times.len(),
        times[times.len() / 2],
        times[times.len() - 1]
    );
    found.sort_by_key(|(_, r)| std::cmp::Reverse(r.start));
    found
}

fn length(r: &Recording) -> i64 {
    (r.end - r.start).whole_seconds()
}

struct Read {
    frames: Vec<(bool, u64, usize)>,
    first_ms: u128,
    took: Duration,
    ended: bool,
}

async fn read(playback: &mut Playback, limit: usize) -> Read {
    let started = Instant::now();
    let (mut frames, mut first_ms, mut ended) = (Vec::new(), 0, false);
    while frames.len() < limit {
        match playback.next_frame().await {
            Ok(Some(f)) => {
                if frames.is_empty() {
                    first_ms = started.elapsed().as_millis();
                    println!("codec {:?}, first is keyframe: {}", f.codec(), f.key);
                }
                frames.push((f.key, f.time, f.data.len()));
            }
            Ok(None) => {
                ended = true;
                break;
            }
            Err(e) => {
                println!("stopped after {} frames: {e}", frames.len());
                break;
            }
        }
    }
    Read {
        frames,
        first_ms,
        took: started.elapsed(),
        ended,
    }
}

fn describe(r: &Read, asked: PrimitiveDateTime) {
    let Some((first, last)) = r.frames.first().zip(r.frames.last()) else {
        println!("no frames; ended: {}", r.ended);
        return;
    };
    let mut gaps: BTreeMap<i64, u32> = BTreeMap::new();
    for pair in r.frames.windows(2) {
        let ms = (pair[1].1.cast_signed() - pair[0].1.cast_signed()) / 1000;
        *gaps.entry(ms).or_default() += 1;
    }
    let offset = clock::from_micros(first.1).map(|t| (t - asked).as_seconds_f64());
    let seconds = last.1.saturating_sub(first.1) as f64 / 1e6;
    println!(
        "{} frames ({} key), {} KB, {seconds:.1} s of video in {:.1} s, first after {} ms at {offset:?} s from the time asked for, ended: {}, ms between frames: {gaps:?}",
        r.frames.len(),
        r.frames.iter().filter(|f| f.0).count(),
        r.frames.iter().map(|f| f.2).sum::<usize>() / 1024,
        r.took.as_secs_f64(),
        r.first_ms,
        r.ended,
    );
}

#[tokio::test]
#[ignore = "needs the real DVR"]
async fn live_smoke() {
    let (dvr, cameras) = real();
    let found = recent(&dvr, &cameras, 3).await;
    let (cam, r) = found
        .iter()
        .find(|(_, r)| (20..300).contains(&length(r)))
        .expect("a recording to play");
    println!("playing {} s, listed as {} KB", length(r), r.size / 1024);
    let channel = Channel::of_camera(*cam).unwrap();
    let slot = dvr.viewer_slot().await.unwrap();

    let mut playback = dvr.play(&slot, channel, r.start, r.end).await.unwrap();
    let whole = read(&mut playback, usize::MAX).await;
    describe(&whole, r.start);
    drop(playback);

    // The same frames must come back whatever time playback starts from.
    let middle = r.start + time::Duration::seconds(length(r) / 2);
    let mut playback = dvr.play(&slot, channel, middle, r.end).await.unwrap();
    let part = read(&mut playback, 100).await;
    describe(&part, middle);
    let same = part
        .frames
        .iter()
        .filter(|f| whole.frames.contains(f))
        .count();
    println!(
        "{same} of {} frames are identical to the first pass",
        part.frames.len()
    );
    drop(playback);

    // A day with recordings must never look empty, even while the DVR is busy.
    let second = dvr.viewer_slot().await.unwrap();
    let mut a = dvr.play(&slot, channel, r.start, r.end).await.unwrap();
    let mut b = dvr.play(&second, channel, middle, r.end).await.unwrap();
    let searches = async {
        let (mut wrong, mut total) = (0, 0);
        for _ in 0..5 {
            for (cam, r) in found.iter().step_by(4) {
                let channel = Channel::of_camera(*cam).unwrap();
                let list = dvr.search(channel, r.start.date()).await;
                total += 1;
                wrong += u32::from(!list.is_ok_and(|l| l.contains(r)));
            }
        }
        println!("{wrong} of {total} repeated searches lost a recording");
    };
    let (a, b, ()) = tokio::join!(read(&mut a, usize::MAX), read(&mut b, usize::MAX), searches);
    describe(&a, r.start);
    describe(&b, middle);

    // The edges of the newest recordings, relative to each other only.
    let newest: Vec<_> = found.iter().take(6).map(|(c, r)| (c, length(r))).collect();
    println!("newest recordings (camera, seconds): {newest:?}");
}

/// What happens when the client stops reading for a long time, and whether three
/// playbacks work at once. Takes about five minutes, because the pauses are real.
#[tokio::test]
#[ignore = "needs the real DVR, and five minutes"]
async fn live_unknowns() {
    let (dvr, cameras) = real();
    let found = recent(&dvr, &cameras, 7).await;
    let (cam, r) = found.iter().max_by_key(|(_, r)| length(r)).unwrap();
    println!("pausing in a recording of {} s", length(r));
    let channel = Channel::of_camera(*cam).unwrap();
    // One slot for all three, to go past the limit that viewers have.
    let slot = dvr.viewer_slot().await.unwrap();
    let paused = |seconds: u64| {
        let (dvr, slot) = (&dvr, &slot);
        async move {
            let mut p = dvr.play(slot, channel, r.start, r.end).await.unwrap();
            let before = read(&mut p, 60).await;
            tokio::time::sleep(Duration::from_secs(seconds)).await;
            let after = read(&mut p, usize::MAX).await;
            let (last, next) = (before.frames.last().unwrap(), after.frames.first());
            let gap = next.map(|n| (n.1.cast_signed() - last.1.cast_signed()) / 1000);
            println!("after a pause of {seconds} s, the next frame is {gap:?} ms later:");
            describe(&after, r.start);
        }
    };
    tokio::join!(paused(45), paused(120), paused(280));
}

/// Whether a recording can be played while it is still being written. Watches for
/// twenty minutes, and needs something to move in front of a camera meanwhile.
#[tokio::test]
#[ignore = "needs the real DVR, movement, and twenty minutes"]
async fn live_in_progress() {
    let (dvr, cameras) = real();
    let found = recent(&dvr, &cameras, 1).await;
    let slot = dvr.viewer_slot().await.unwrap();
    let today = found.first().expect("a recording today").1.start.date();
    let mut known: Vec<_> = found.iter().map(|(c, r)| (*c, r.start, r.end)).collect();
    for _ in 0..240 {
        tokio::time::sleep(Duration::from_secs(5)).await;
        for &cam in &cameras {
            let channel = Channel::of_camera(cam).unwrap();
            let list = dvr.search(channel, today).await.expect("the search works");
            for r in list {
                if known.contains(&(cam, r.start, r.end)) {
                    continue;
                }
                let grew = known.iter().any(|k| k.0 == cam && k.1 == r.start);
                known.push((cam, r.start, r.end));
                println!("camera {cam}: new entry, {} s, grew: {grew}", length(&r));
                match dvr.play(&slot, channel, r.start, r.end).await {
                    Ok(mut p) => describe(&read(&mut p, usize::MAX).await, r.start),
                    Err(e) => println!("cannot be played: {e}"),
                }
            }
        }
    }
}

/// How near the first and last frames come to the times asked for, for whole recordings
/// and for parts of them. Decides when a save counts as complete.
#[tokio::test]
#[ignore = "needs the real DVR"]
async fn live_edges() {
    let (dvr, cameras) = real();
    let found = recent(&dvr, &cameras, 4).await;
    let slot = dvr.viewer_slot().await.unwrap();
    // The newest may still be being written.
    let short = found.iter().skip(3).filter(|(_, r)| length(r) <= 40);
    let long = found.iter().skip(3).filter(|(_, r)| length(r) > 60).take(1);
    let deadline = Instant::now() + Duration::from_secs(45);
    for (cam, r) in long.chain(short.step_by(3)) {
        let channel = Channel::of_camera(*cam).unwrap();
        let third = time::Duration::seconds(length(r) / 3);
        let edges = async |what, start, end| {
            let mut p = dvr.play(&slot, channel, start, end).await.unwrap();
            let mut frames: Vec<u64> = Vec::new();
            while let Ok(Some(f)) = p.next_frame().await {
                frames.push(f.time);
            }
            let from = |micros: Option<&u64>, t: PrimitiveDateTime| {
                let at = micros.and_then(|m| clock::from_micros(*m));
                at.map(|at| (at - t).as_seconds_f64())
            };
            println!(
                "{what} {} s: first {:?}, last {:?}, longest gap {:?} ms",
                (end - start).whole_seconds(),
                from(frames.first(), start),
                from(frames.last(), end),
                frames
                    .windows(2)
                    .map(|w| w[1].saturating_sub(w[0]) / 1000)
                    .max(),
            );
        };
        tokio::join!(
            edges("whole", r.start, r.end),
            edges("part", r.start + third, r.end - third)
        );
        if Instant::now() > deadline {
            break;
        }
    }
}

/// How the DVR cuts frames into fragments, which the limits in `wire.rs` rely on.
#[tokio::test]
#[ignore = "needs the real DVR"]
async fn live_fragments() {
    use super::wire::{MessageDecoder, Packet, PacketDecoder, Request, OPEN_PLAYBACK};
    let (dvr, cameras) = real();
    let found = recent(&dvr, &cameras, 2).await;
    let session = dvr.session().await.unwrap();
    // Frames, fragments that were not 1400 bytes although others followed, frames
    // whose fragments differed in the header, and the most fragments.
    let (mut frames, mut uneven, mut mixed, mut most) = (0u32, 0u32, 0u32, 0);
    for &cam in &cameras {
        let mine = found.iter().filter(|(c, _)| *c == cam);
        let Some((_, r)) = mine.max_by_key(|(_, r)| length(r)) else {
            continue;
        };
        let mut link = dvr.connect().await.unwrap();
        let open = Request::OpenPlayback {
            session: session.id,
            channel: Channel::of_camera(cam).unwrap(),
            start: r.start,
            end: r.end,
        };
        let sequence = link.send(&open).await.unwrap();
        let mut decoder = MessageDecoder::default();
        let reply = link.reply(&mut decoder, OPEN_PLAYBACK, sequence).await;
        assert_eq!(reply.unwrap().ack, 0);
        link.send(&Request::MoreData).await.unwrap();
        let mut packets = PacketDecoder::new(decoder.into_rest());
        let (mut read, mut same) = (0u32, (0, 0));
        'video: while read < 1500 {
            while let Some(packet) = packets.next_packet() {
                let Packet::Fragment(f) = packet else {
                    break 'video;
                };
                if f.index == 0 {
                    same = (f.count, f.frame);
                }
                mixed += u32::from(same != (f.count, f.frame));
                if f.index + 1 < f.count {
                    uneven += u32::from(f.payload.len() != 1400);
                    continue;
                }
                most = most.max(f.count);
                (read, frames) = (read + 1, frames + 1);
            }
            let received = tokio::time::timeout(Duration::from_secs(3), async {
                link.receive(packets.buffer()).await
            });
            if !matches!(received.await, Ok(Ok(()))) {
                break;
            }
        }
    }
    println!("{frames} frames, {uneven} uneven fragments, {mixed} mixed headers, at most {most} fragments");
}
