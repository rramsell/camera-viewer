//! The client against the fake DVR.

use std::future::Future;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::Arc;
use std::time::Duration;

use time::Date;
use tokio::time::Instant;

use super::clock::parse_date;
use super::fake::{at, h264, quick, Fake, Search, Video};
use super::*;
use crate::source::{Place, Source};

fn camera(n: u32) -> Channel {
    Channel::of_camera(n).unwrap()
}

fn day() -> Date {
    parse_date("2026-12-10").unwrap()
}

const LOGIN: u16 = 0x1F;

/// Waits for something that happens in another task.
pub async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    for _ in 0..500 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never happened: {what}");
}

#[tokio::test]
async fn searches_share_one_login() {
    let fake = Fake::start().await;
    let dvr = fake.client(quick());
    let (one, two, three) = tokio::join!(
        dvr.search(camera(1), day()),
        dvr.search(camera(2), day()),
        dvr.search(camera(3), day()),
    );
    let one = one.unwrap();
    assert_eq!(one.len(), 2);
    assert_eq!(one[0].start, at("2026-12-10T08:00:00"));
    assert_eq!(one[1].end, at("2026-12-10T09:31:00"));
    assert_eq!(two.unwrap().len(), 1);
    assert_eq!(three, Ok(vec![]));
    assert_eq!(fake.count(LOGIN), 1);
}

#[tokio::test]
async fn failed_searches_are_errors_never_empty() {
    let fake = Fake::start().await;
    let dvr = fake.client(quick());
    for (mode, want) in [
        (Search::Refuse(9), DvrError::Refused(9)),
        (Search::Silent, DvrError::Lost),
        (
            Search::Garbage,
            DvrError::Garbled("the DVR sent an unreadable list of recordings"),
        ),
        (Search::Drop, DvrError::Lost),
        (
            Search::Oversized,
            DvrError::Garbled("the DVR sent a message that is too long"),
        ),
    ] {
        fake.set(|s| s.search = mode);
        assert_eq!(dvr.search(camera(3), day()).await, Err(want), "{mode:?}");
    }
    // And it recovers by itself.
    fake.set(|s| s.search = Search::Slow(Duration::from_millis(200)));
    assert_eq!(dvr.search(camera(2), day()).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_refused_login_is_not_repeated() {
    let fake = Fake::start().await;
    let dvr = fake.client(quick());
    fake.set(|s| s.login_ack = 12);
    for _ in 0..5 {
        let (a, b) = tokio::join!(dvr.search(camera(1), day()), dvr.search(camera(2), day()));
        assert_eq!(a, Err(DvrError::LoginRefused(12)));
        assert_eq!(b, Err(DvrError::LoginRefused(12)));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(fake.count(LOGIN), 1);
}

#[tokio::test]
async fn too_many_users_is_retried_sooner() {
    let fake = Fake::start().await;
    let dvr = fake.client(quick());
    fake.set(|s| s.login_ack = 66);
    assert!(dvr.search(camera(1), day()).await.is_err());
    fake.set(|s| s.login_ack = 0);
    assert_eq!(
        dvr.search(camera(1), day()).await,
        Err(DvrError::LoginRefused(66))
    );
    tokio::time::sleep(quick().too_many_users).await;
    assert!(dvr.search(camera(1), day()).await.is_ok());
    assert_eq!(fake.count(LOGIN), 2);
}

/// Someone closing the page must not hide a refusal and so allow another attempt.
#[tokio::test]
async fn a_refusal_counts_even_if_nobody_waited_for_it() {
    let fake = Fake::start().await;
    let dvr = fake.client(quick());
    fake.set(|s| s.login_ack = 12);
    for _ in 0..10 {
        let search = dvr.search(camera(1), day());
        let _ = tokio::time::timeout(Duration::from_millis(1), search).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(dvr.search(camera(1), day()).await.is_err());
    assert_eq!(fake.count(LOGIN), 1);
}

#[tokio::test]
async fn unanswered_logins_are_spaced_further_and_further_apart() {
    let fake = Fake::start().await;
    fake.set(|s| s.login_silent = true);
    let dvr = fake.client(Timing {
        reply: Duration::from_millis(20),
        login_spacing: Duration::from_millis(50),
        ..quick()
    });
    let started = std::time::Instant::now();
    while started.elapsed() < Duration::from_secs(1) {
        assert!(dvr.search(camera(1), day()).await.is_err());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let logins = fake.count(LOGIN);
    assert!((2..=5).contains(&logins), "{logins} logins");
}

#[tokio::test]
async fn credentials_that_do_not_fit_are_never_sent() {
    let fake = Fake::start().await;
    let long = "x".repeat(37);
    let dvr = Dvr::new("127.0.0.1", fake.port, "u", &long, quick());
    assert_eq!(
        dvr.search(camera(1), day()).await,
        Err(DvrError::BadCredentials)
    );
    assert_eq!(fake.received.lock().unwrap().len(), 0);
}

#[tokio::test]
async fn main_connection_closes_when_idle_but_not_during_playback() {
    let fake = Fake::start().await;
    let dvr = fake.client(Timing {
        idle: Duration::from_millis(200),
        ..quick()
    });
    let slot = dvr.viewer_slot().await.unwrap();
    let (start, end) = (at("2026-12-10T08:00:00"), at("2026-12-10T08:00:20"));
    let playback = dvr.play(&slot, camera(1), start, end).await.unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(fake.connections.load(SeqCst), 2, "main and playback");
    assert!(fake.count(0x20) >= 3, "keepalives");
    drop(playback);
    let open = || fake.connections.load(SeqCst);
    eventually("both connections closed", || open() == 0).await;
    // The next search logs in again.
    assert!(dvr.search(camera(1), day()).await.is_ok());
    assert_eq!(fake.count(LOGIN), 2);
}

async fn open(dvr: &Arc<Dvr>, slot: &Slot) -> Playback {
    let (start, end) = (at("2026-12-10T08:00:02"), at("2026-12-10T08:00:20"));
    dvr.play(slot, camera(1), start, end).await.unwrap()
}

#[tokio::test]
async fn plays_every_frame_from_the_time_asked_for() {
    let fake = Fake::start().await;
    let dvr = fake.client(quick());
    let slot = dvr.viewer_slot().await.unwrap();
    let mut playback = open(&dvr, &slot).await;
    let mut frames = Vec::new();
    while let Some(f) = playback.next_frame().await.unwrap() {
        frames.push(f);
    }
    assert_eq!(frames.len(), 18 * 15);
    assert!(frames[0].key && !frames[1].key && frames[15].key);
    assert_eq!(frames[1].data, h264::picture(31, 0));
    let asked = at("2026-12-10T08:00:02").assume_utc().unix_timestamp();
    let asked = asked.unsigned_abs() * 1_000_000;
    assert_eq!(frames[0].time - asked, fake::KEYFRAME_OFFSET);
    assert!(playback.next_frame().await.unwrap().is_none(), "still over");

    let received = fake.received.lock().unwrap().clone();
    // Whether one is due before the end depends on how fast this ran.
    let keepalive = (0x20, 0);
    let kinds: std::collections::BTreeSet<_> =
        received.into_iter().filter(|m| *m != keepalive).collect();
    let login_open_and_data = [(0x1F, 0), (0x79, 0), (0x7A, 0x79)];
    assert_eq!(kinds, login_open_and_data.into());
}

#[tokio::test]
async fn playback_failures() {
    let fake = Fake::start().await;
    let dvr = fake.client(quick());
    let slot = dvr.viewer_slot().await.unwrap();
    for (video, frames, want) in [
        (Video::DropAt(20), 20, DvrError::Lost),
        (Video::StallAfter(5), 5, DvrError::Lost),
        (
            Video::HugeFrame,
            0,
            DvrError::Garbled("the DVR sent a video frame that is too large"),
        ),
    ] {
        fake.set(|s| s.video = video);
        let mut playback = open(&dvr, &slot).await;
        let mut got = 0;
        let error = loop {
            match playback.next_frame().await {
                Ok(Some(_)) => got += 1,
                Ok(None) => panic!("{video:?} looked like a normal end"),
                Err(e) => break e,
            }
        };
        assert_eq!((got, error), (frames, want), "{video:?}");
    }
    // The stalled playback asked again four times after the first request.
    assert_eq!(fake.count(0x7A), 1 + 5 + 1);

    fake.set(|s| s.video = Video::Garbage);
    let mut playback = open(&dvr, &slot).await;
    while let Ok(Some(_)) = playback.next_frame().await {}

    fake.set(|s| s.video = Video::Refuse(50));
    let (start, end) = (at("2026-12-10T08:00:00"), at("2026-12-10T08:00:20"));
    let refused = dvr.play(&slot, camera(1), start, end).await;
    assert_eq!(refused.err(), Some(DvrError::Refused(50)));
}

/// What has arrived is read without waiting, so without turns nothing else would run.
#[tokio::test]
async fn reading_lets_others_have_a_turn() {
    let fake = Fake::start().await;
    fake.set(|s| s.video = Video::Crumbs);
    let dvr = fake.client(quick());
    let slot = dvr.viewer_slot().await.unwrap();
    let mut playback = open(&dvr, &slot).await;
    // Until all of it is there to be read.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut turns = 0;
    let mut next = Box::pin(playback.next_frame());
    let end = std::future::poll_fn(|cx| {
        turns += 1;
        next.as_mut().poll(cx)
    });
    assert!(end.await.unwrap().is_none());
    assert!(turns > 6000 / 600, "only {turns} for 6000 packets");
}

/// Every frame comes in time, but all of them together take far too long.
#[tokio::test]
async fn a_dvr_slower_than_the_video_itself_is_given_up() {
    let fake = Fake::start().await;
    fake.set(|s| s.video = Video::Slow(Duration::from_millis(600)));
    let (start, end) = (at("2026-12-10T08:00:00"), at("2026-12-10T08:00:01"));
    // So that it is neither one wait that is too long, nor silence.
    let timing = Timing {
        ask_again: Duration::from_millis(500),
        frame: Duration::from_secs(1),
        ..quick()
    };
    let dvr = fake.client(timing);
    let mut source = Source::new(dvr, Place::Save, camera(1), start, end);
    let (started, mut frames) = (Instant::now(), 0);
    let error = loop {
        match source.frame().await {
            Ok(Some(_)) => frames += 1,
            Ok(None) => panic!("all {frames} frames came"),
            Err(e) => break e,
        }
    };
    assert_eq!(error, DvrError::Lost);
    assert!((4..15).contains(&frames), "{frames} frames");
    assert!(started.elapsed() < Duration::from_secs(6));
}

#[tokio::test]
async fn a_range_without_a_recording_ends_at_once() {
    let fake = Fake::start().await;
    let dvr = fake.client(quick());
    let slot = dvr.viewer_slot().await.unwrap();
    let (start, end) = (at("2026-12-11T08:00:00"), at("2026-12-11T08:00:20"));
    let mut playback = dvr.play(&slot, camera(1), start, end).await.unwrap();
    assert!(playback.next_frame().await.unwrap().is_none());
}

#[tokio::test]
async fn one_playback_is_always_kept_for_saving() {
    let fake = Fake::start().await;
    let dvr = fake.client(quick());
    let first = dvr.viewer_slot().await.unwrap();
    let _second = dvr.viewer_slot().await.unwrap();
    assert_eq!(dvr.viewer_slot().await.err(), Some(DvrError::Busy));
    // A place freed while someone waits goes to them.
    let (next, ()) = tokio::join!(dvr.viewer_slot(), async {
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(first);
    });
    assert!(next.is_ok());
}

/// Nothing is read ahead of what is asked for, so the DVR has to wait.
#[tokio::test]
async fn unread_video_stays_with_the_dvr() {
    let fake = Fake::start().await;
    fake.set(|s| s.padding = 200_000);
    let dvr = fake.client(quick());
    let slot = dvr.viewer_slot().await.unwrap();
    let mut playback = open(&dvr, &slot).await;
    playback.next_frame().await.unwrap().unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = fake.video_bytes.load(SeqCst);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(fake.video_bytes.load(SeqCst), before, "the DVR is waiting");
    assert!(before < 40_000_000, "{before} bytes left the DVR");

    drop(playback);
    let open = || fake.playbacks.load(SeqCst);
    eventually("the playback closed", || open() == 0).await;
}

#[test]
fn errors_do_not_contain_credentials() {
    for e in [
        DvrError::LoginRefused(12),
        DvrError::BadCredentials,
        DvrError::Unreachable,
    ] {
        assert!(!format!("{e} {e:?}").contains(fake::PASSWORD));
        assert_eq!((e.affects_all(), e.code().is_empty()), (true, false));
    }
}
