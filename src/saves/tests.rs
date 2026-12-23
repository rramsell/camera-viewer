//! Whole saves: the real routes, queue and uploader, with real ffmpeg, a fake DVR and a
//! fake Proton.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{json, Value};

use super::fetch::Fetcher;
use super::*;
use crate::dvr::fake::{quick, Search, Video};
use crate::tests::{Site, FIRST, TOKEN};
use crate::uploader::fake::{self, video_in, FakeProton};

struct Setup {
    site: Site,
    proton: FakeProton,
}

impl Setup {
    async fn new(name: &str) -> Self {
        Self::with_parts(name, usize::MAX).await
    }

    async fn with_parts(name: &str, split_at: usize) -> Self {
        let proton = FakeProton::start(&format!("full-{name}")).await;
        let uploader = Some((proton.host.as_str(), fake::TOKEN));
        let host = proton.host.clone();
        let name = format!("save-{name}");
        let site = Site::start_with(&name, quick(), uploader, |state| {
            let dvr = state.recordings.dvr.clone();
            let spool = state.cfg.spool.as_ref();
            let mut fetcher = Fetcher::new(dvr, &host, fake::TOKEN, spool);
            fetcher.split_at = split_at;
            let path = format!("{}/saves.json", state.cfg.data_dir);
            state.saves = Saves::build(&path, Some(Box::new(fetcher)), Box::new(unix_time), 1);
        });
        let site = site.await;
        Setup { site, proton }
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let origin = format!("https://{}", self.site.host);
        let body = body.to_string();
        self.site.post(path, Some(TOKEN), &origin, &body).await
    }

    async fn save(&self, camera: u32, start: &str, end: &str) -> String {
        let body = json!({"camera": camera, "start": start, "end": end});
        let (status, job) = self.post("/api/saves", body).await;
        assert_eq!(status, 200, "{job}");
        job["id"].as_str().unwrap().to_string()
    }

    async fn job(&self, id: &str) -> Value {
        let reply = self.site.json("/api/saves").await;
        let mut jobs = reply["saves"].as_array().unwrap().iter();
        jobs.find(|j| j["id"] == id).unwrap().clone()
    }

    /// Waits for a job to get into a state.
    async fn wait(&self, id: &str, state: &str) -> Value {
        for _ in 0..1500 {
            let job = self.job(id).await;
            if job["state"] == state {
                return job;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("not {state} but {}", self.job(id).await);
    }

    async fn now(&self, id: &str, what: &str) {
        let path = format!("/api/saves/{id}/{what}");
        assert_eq!(self.post(&path, json!({})).await.0, 200);
    }

    /// No video in either volume or in the spool, and the DVR let go.
    async fn assert_clean(&self) {
        self.proton.assert_clean().await;
        self.site.state.saves.flush();
        // Windows takes a moment to let go of the file of a program that was killed.
        let spool = self.site.dir.join("spool");
        let empty = || std::fs::read_dir(&spool).unwrap().next().is_none();
        crate::dvr::tests::eventually("the spool is empty", empty).await;
        assert_eq!(video_in(&self.site.dir), Vec::<PathBuf>::new());
        self.site.all_closed().await;
    }
}

const START: &str = "2026-12-10T08:00:00";
const END: &str = "2026-12-10T08:00:20";

#[tokio::test]
async fn a_recording_is_saved() {
    let t = Setup::new("whole").await;
    let id = t.save(1, START, END).await;
    let job = t.wait(&id, "saved").await;
    let name = format!("2026-12-10_08-00-00_Front-door_{id}.mp4");
    assert_eq!(job["files"], json!([name]));
    assert_eq!(job["error"], Value::Null);
    assert_eq!(t.proton.frames(), [20 * 15], "every frame");
    assert_eq!(t.site.json("/api/saves").await["proton"], "connected");
    t.assert_clean().await;

    // A part of it, from another camera with a hostile name.
    let id = t
        .save(2, "2026-12-10T10:00:01", "2026-12-10T10:00:04")
        .await;
    let job = t.wait(&id, "saved").await;
    let name = format!("2026-12-10_10-00-01_help-rm-rf-HOME_{id}.mp4");
    assert_eq!(job["files"], json!([name]));
    assert_eq!(t.proton.files().len(), 2);
    t.assert_clean().await;
}

#[tokio::test]
async fn a_dropped_connection_is_never_taken_for_the_end() {
    let t = Setup::new("drop").await;
    // Once: it carries on from there.
    t.site.fake.set(|s| s.video = Video::DropAt(100));
    let id = t.save(1, START, END).await;
    t.wait(&id, "saved").await;
    assert_eq!(t.proton.frames(), [20 * 15]);

    // At the same place every time: nothing is uploaded, and all of it is fetched again
    // later.
    t.site.fake.set(|s| s.video = Video::StallAfter(20));
    let id = t
        .save(1, "2026-12-10T09:30:00", "2026-12-10T09:30:30")
        .await;
    let job = t.wait(&id, "retrying").await;
    assert_eq!(job["error"], "dvr_lost");
    assert!(job["retry_in"].is_u64());
    assert_eq!(t.proton.files().len(), 1);
    t.assert_clean().await;
    t.site.fake.set(|s| s.video = Video::Normal);
    t.now(&id, "retry").await;
    t.wait(&id, "saved").await;
    assert_eq!(t.proton.frames(), [20 * 15, 30 * 15]);
}

/// The DVR says that this is the end, but it is not.
#[tokio::test]
async fn too_little_video_is_a_failure() {
    let t = Setup::new("less").await;
    let id = t
        .save(1, "2026-12-10T09:30:00", "2026-12-10T09:31:00")
        .await;
    t.wait(&id, "saved").await;
    t.site.fake.set(|s| s.ends_early = 10);
    let id = t.save(1, START, END).await;
    let job = t.wait(&id, "retrying").await;
    assert_eq!(job["error"], "short");
    assert_eq!(t.proton.files().len(), 1);
    t.assert_clean().await;
}

/// The DVR goes on past the end that was asked for, and never says that it is done.
#[tokio::test]
async fn video_without_end_is_cut_at_the_end() {
    let t = Setup::new("endless").await;
    t.site.fake.set(|s| s.video = Video::Endless);
    let id = t.save(1, START, END).await;
    t.wait(&id, "saved").await;
    let frames = t.proton.frames()[0];
    assert!((20 * 15..=23 * 15).contains(&frames), "{frames} frames");
    t.assert_clean().await;

    // The time stands still, so the end never comes.
    t.site.fake.set(|s| s.video = Video::Frozen);
    let stuck = t
        .save(1, "2026-12-10T09:30:00", "2026-12-10T09:30:05")
        .await;
    assert_eq!(t.wait(&stuck, "failed").await["error"], "too_much");
    assert_eq!(t.proton.files().len(), 1);
    t.assert_clean().await;
}

/// Small enough parts for one save to need more than it may have.
#[tokio::test]
async fn a_save_has_a_limited_number_of_parts() {
    let t = Setup::with_parts("many", 1).await;
    let id = t.save(1, START, END).await;
    let job = t.wait(&id, "failed").await;
    assert_eq!(job["error"], "too_much");
    assert_eq!(job["files"].as_array().unwrap().len(), 10);
    t.assert_clean().await;
}

/// The queue must go on, whatever the DVR does with one recording.
#[tokio::test]
async fn a_recording_that_never_comes_does_not_hold_up_the_next() {
    for (name, video, error) in [
        ("nokey", Video::NoKeyframe, "short"),
        ("trickle", Video::Trickle(0), "dvr_lost"),
        ("later", Video::Trickle(15), "dvr_lost"),
        ("slow", Video::Slow(Duration::from_millis(250)), "dvr_lost"),
    ] {
        let t = Setup::new(name).await;
        t.site.fake.set(|s| s.video = video);
        let id = t.save(1, START, "2026-12-10T08:00:03").await;
        assert_eq!(t.wait(&id, "retrying").await["error"], error, "{name}");
        t.site.fake.set(|s| s.video = Video::Normal);
        let next = t
            .save(1, "2026-12-10T09:30:00", "2026-12-10T09:30:05")
            .await;
        t.wait(&next, "saved").await;
        t.assert_clean().await;
    }
}

#[tokio::test]
async fn gaps_in_a_recording_are_not_hidden() {
    let t = Setup::new("gaps").await;
    t.site.fake.set(|s| s.video = Video::Gap(5));
    let id = t.save(1, START, END).await;
    assert_eq!(t.wait(&id, "retrying").await["error"], "short");
    assert_eq!(t.job(&id).await["missing"], 0);
    t.now(&id, "retry").await;
    let job = t.wait(&id, "saved").await;
    assert_eq!(job["missing"], 5);
    assert_eq!(t.proton.frames(), [15 * 15]);

    // With most of it missing there is hardly anything to keep.
    t.site.fake.set(|s| s.video = Video::Gap(20));
    let id = t
        .save(1, "2026-12-10T09:30:00", "2026-12-10T09:30:30")
        .await;
    for _ in 0..3 {
        assert_eq!(t.wait(&id, "retrying").await["error"], "short");
        t.now(&id, "retry").await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    t.wait(&id, "retrying").await;
    assert_eq!(t.proton.files().len(), 1);
    t.assert_clean().await;
}

#[tokio::test]
async fn many_short_gaps_are_not_hidden_either() {
    let t = Setup::new("sparse").await;
    t.site.fake.set(|s| s.video = Video::Sparse(4, 12));
    let id = t.save(1, START, END).await;
    assert_eq!(t.wait(&id, "retrying").await["error"], "short");
    t.now(&id, "retry").await;
    let missing = t.wait(&id, "saved").await["missing"].as_u64().unwrap();
    assert!((7..=8).contains(&missing), "{missing} s");

    // One picture every two seconds, from the very start.
    t.site.fake.set(|s| s.video = Video::Sparse(0, 60));
    let id = t
        .save(1, "2026-12-10T09:30:00", "2026-12-10T09:30:30")
        .await;
    for _ in 0..3 {
        assert_eq!(t.wait(&id, "retrying").await["error"], "short");
        t.now(&id, "retry").await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    t.wait(&id, "retrying").await;
    assert_eq!(t.proton.files().len(), 1);
    t.assert_clean().await;
}

#[tokio::test]
async fn a_finished_save_can_be_sent_again_under_the_same_name() {
    let t = Setup::new("again").await;
    let id = t.save(1, START, END).await;
    let job = t.wait(&id, "saved").await;
    let files = t.proton.files();
    let uploads = t.proton.count("upload");

    // Still there, so the tool skips it.
    t.now(&id, "retry").await;
    t.wait(&id, "saved").await;
    assert_eq!(t.proton.files(), files);
    assert_eq!(t.proton.count("upload"), uploads + 1, "it was sent anew");

    // Deleted in Proton Drive by someone.
    t.proton.set("files", json!({}));
    t.now(&id, "retry").await;
    assert_eq!(t.wait(&id, "saved").await["files"], job["files"]);
    assert_eq!(t.proton.files(), files);
    t.assert_clean().await;
}

#[tokio::test]
async fn a_save_that_is_not_on_disk_is_not_called_done() {
    let t = Setup::new("unsaved").await;
    t.site.state.saves.flush();
    std::fs::create_dir(t.site.dir.join("saves.json.tmp")).unwrap();
    let body = json!({"camera": 1, "start": START, "end": END});
    let answer = t.post("/api/saves", body).await;
    assert_eq!(answer, (500, json!({"error": "not_saved"})));
    let list = t.site.json("/api/saves").await;
    let id = list["saves"][0]["id"].as_str().unwrap();
    t.wait(id, "saved").await;
}

#[tokio::test]
async fn a_long_recording_arrives_in_parts() {
    // About ten seconds each.
    let t = Setup::with_parts("parts", 400_000).await;
    // The second upload fails. The first part is not sent again.
    t.proton.uploads(&["", "network"]);
    let (from, to) = ("2026-12-10T09:30:00", "2026-12-10T09:31:00");
    let id = t.save(1, from, to).await;
    t.wait(&id, "retrying").await;
    t.now(&id, "retry").await;
    let job = t.wait(&id, "saved").await;
    let files = job["files"].as_array().unwrap();
    assert!(files.len() > 2);
    for (n, file) in files.iter().enumerate() {
        let part = format!("{id}_part{}.mp4", n + 1);
        assert!(file.as_str().unwrap().ends_with(&part), "{file}");
    }
    let frames = t.proton.frames();
    assert_eq!(frames.iter().sum::<u64>(), 60 * 15, "{frames:?}");
    assert!(frames.iter().all(|f| f % 15 == 0), "split at keyframes");
    assert_eq!(
        t.proton.count("upload"),
        files.len() + 2,
        "and once for the folder"
    );
    t.assert_clean().await;
}

#[tokio::test]
async fn an_upload_that_crashed_at_the_end_makes_no_duplicate() {
    let t = Setup::new("crash").await;
    t.proton.uploads(&["crash_after"]);
    let id = t.save(1, START, END).await;
    assert_eq!(t.wait(&id, "retrying").await["error"], "unknown");
    t.now(&id, "retry").await;
    t.wait(&id, "saved").await;
    assert_eq!(t.proton.files().len(), 1);
    t.assert_clean().await;
}

#[tokio::test]
async fn a_file_listed_with_another_size_is_not_saved() {
    let t = Setup::new("size").await;
    t.proton.uploads(&["wrong_size"]);
    let id = t.save(1, START, END).await;
    for _ in 0..2 {
        assert_eq!(t.wait(&id, "retrying").await["error"], "mismatch");
        t.now(&id, "retry").await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // After the second time it gets a name of its own.
    let job = t.wait(&id, "saved").await;
    let name = format!("2026-12-10_08-00-00_Front-door_{id}-2.mp4");
    assert_eq!(job["files"], json!([name]));
    assert_eq!(t.proton.files().len(), 2, "the other is left alone");
    t.assert_clean().await;
}

#[tokio::test]
async fn cancelling_while_uploading_stops_the_tool() {
    let t = Setup::new("cancel").await;
    t.proton.uploads(&["hang"]);
    let id = t.save(1, START, END).await;
    t.wait(&id, "uploading").await;
    t.now(&id, "cancel").await;
    assert_eq!(t.job(&id).await["state"], "cancelled");
    t.assert_clean().await;
    // While fetching: this one takes a while.
    t.site.fake.set(|s| s.video = Video::StallAfter(20));
    let other = t
        .save(1, "2026-12-10T09:30:00", "2026-12-10T09:31:00")
        .await;
    t.wait(&other, "fetching").await;
    t.now(&other, "cancel").await;
    t.assert_clean().await;
    assert_eq!(t.proton.files(), []);
}

#[tokio::test]
async fn a_recording_that_is_gone_fails_with_a_reason() {
    let t = Setup::new("gone").await;
    t.proton.uploads(&["network"]);
    let id = t.save(1, START, END).await;
    t.wait(&id, "retrying").await;
    t.site.fake.set(|s| s.recordings.clear());
    t.now(&id, "retry").await;
    assert_eq!(t.wait(&id, "failed").await["error"], "gone");
    // Not being able to look is something else.
    t.site.fake.set(|s| s.search = Search::Refuse(9));
    t.now(&id, "retry").await;
    assert_eq!(t.wait(&id, "retrying").await["error"], "dvr_failed");
    t.assert_clean().await;
}

/// Records until just now, so it may still be going on.
#[tokio::test]
async fn a_growing_recording_is_saved_once_it_has_ended() {
    let t = Setup::new("growing").await;
    let now = time::OffsetDateTime::now_utc()
        .replace_nanosecond(0)
        .unwrap();
    let start = PrimitiveDateTime::new(now.date(), now.time()) - time::Duration::seconds(20);
    let until = |s: i64| start + time::Duration::seconds(s);
    t.site
        .fake
        .set(|s| s.recordings = vec![(1, start, until(5))]);
    let id = t.save(1, &format_time(start), &format_time(until(5))).await;
    let growing = async |job: Value| job["state"] == "queued" && job["error"] == "growing";
    while !growing(t.job(&id).await).await {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    t.site
        .fake
        .set(|s| s.recordings = vec![(1, start, until(12))]);
    let job = t.wait(&id, "saved").await;
    assert_eq!(
        job["end"],
        format_time(until(12)),
        "all of it was asked for"
    );
    assert_eq!(t.proton.frames(), [12 * 15]);
}

#[tokio::test]
async fn watching_goes_on_during_a_save() {
    let t = Setup::new("watch").await;
    let mut viewers = [t.site.play(FIRST).await, t.site.play(FIRST).await];
    for v in &mut viewers {
        v.drain().await;
    }
    t.proton.uploads(&["hang"]);
    let id = t
        .save(1, "2026-12-10T09:30:00", "2026-12-10T09:31:00")
        .await;
    t.wait(&id, "uploading").await;
    let mut third = t.site.play(FIRST).await;
    assert_eq!(
        third.finish().await,
        4002,
        "the place for saves is not for viewers"
    );
    for v in &mut viewers {
        v.credit(1000.0).await;
        assert_eq!(v.finish().await, 1000);
        assert_eq!(v.samples, 20 * 15);
    }
    t.now(&id, "cancel").await;
}

#[tokio::test]
async fn signing_in_again_carries_on() {
    let t = Setup::new("signin").await;
    t.proton.set("signed_out", json!(true));
    let id = t.save(1, START, END).await;
    let job = t.wait(&id, "paused").await;
    assert_eq!(job["error"], "signed_out");
    assert_eq!(t.site.json("/api/saves").await["proton"], "signed_out");
    assert_eq!(t.site.fake.count(0x79), 0, "nothing is fetched for nothing");
    t.proton.set("signed_out", json!(false));
    t.now(&id, "retry").await;
    t.wait(&id, "saved").await;
}

#[tokio::test]
async fn bad_requests_are_refused() {
    let t = Setup::new("bad").await;
    let (from, to) = (START, END);
    for (body, status, error) in [
        (json!({}), 400, "bad_request"),
        (json!({"camera": 1, "start": from}), 400, "bad_request"),
        (
            json!({"camera": 1, "start": from, "end": to, "x": 1}),
            400,
            "bad_request",
        ),
        (
            json!({"camera": "1", "start": from, "end": to}),
            400,
            "bad_request",
        ),
        (
            json!({"camera": 9, "start": from, "end": to}),
            400,
            "bad_request",
        ),
        (
            json!({"camera": 1, "start": to, "end": from}),
            400,
            "bad_request",
        ),
        (
            json!({"camera": 1, "start": from, "end": from}),
            400,
            "bad_request",
        ),
        (
            json!({"camera": 1, "start": "2026-02-30T00:00:00", "end": to}),
            400,
            "bad_request",
        ),
        (
            json!({"camera": 1, "start": from, "end": "2026-12-10T08:15:01"}),
            400,
            "bad_request",
        ),
        // Longer than the recording, and between two.
        (
            json!({"camera": 1, "start": from, "end": "2026-12-10T08:00:21"}),
            409,
            "not_listed",
        ),
        (
            json!({"camera": 1, "start": "2026-12-10T09:00:00", "end": "2026-12-10T09:00:09"}),
            409,
            "not_listed",
        ),
        (
            json!({"camera": 2, "start": from, "end": to}),
            409,
            "not_listed",
        ),
    ] {
        let answer = t.post("/api/saves", body.clone()).await;
        assert_eq!(answer, (status, json!({"error": error})), "{body}");
    }
    let huge = json!({"camera": 1, "start": from, "end": "9".repeat(5000)});
    assert_eq!(t.post("/api/saves", huge).await.0, 400);
    for path in ["nothing/retry", "..%2F..%2Fx/cancel", "-1/cancel"] {
        assert_eq!(
            t.post(&format!("/api/saves/{path}"), json!({})).await.0,
            404
        );
    }
    assert_eq!(t.site.json("/api/saves").await["saves"], json!([]));
    t.site.fake.set(|s| s.search = Search::Refuse(9));
    let elsewhen =
        json!({"camera": 1, "start": "2026-12-01T08:00:00", "end": "2026-12-01T08:00:09"});
    let answer = t.post("/api/saves", elsewhen).await;
    assert_eq!(answer, (502, json!({"error": "failed"})));
}

#[tokio::test]
async fn every_route_needs_a_sign_in_and_this_origin() {
    let t = Setup::new("auth").await;
    let id = t.save(1, START, END).await;
    t.wait(&id, "saved").await;
    let own = format!("https://{}", t.site.host);
    let body = json!({"camera": 1, "start": START, "end": "2026-12-10T08:00:05"}).to_string();
    let paths = [
        "/api/saves".to_string(),
        format!("/api/saves/{id}/retry"),
        format!("/api/saves/{id}/cancel"),
    ];
    for path in &paths {
        for token in [None, Some("wrong")] {
            assert_eq!(t.site.post(path, token, &own, &body).await.0, 401, "{path}");
        }
        for origin in ["https://other.example", "null", "http://localhost"] {
            let answer = t.site.post(path, Some(TOKEN), origin, &body).await;
            assert_eq!(answer.0, 403, "{path} from {origin}");
        }
    }
    assert_eq!(t.site.get("/api/saves", None).await.0, 401);
    let (_, head, text) = t.site.get("/api/saves", Some(TOKEN)).await;
    assert!(head.contains("no-store"));
    assert!(!text.contains(fake::TOKEN) && !text.contains(&t.proton.host));
    assert_eq!(
        t.site.json("/api/saves").await["saves"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

/// An `.env` from before there were saves.
#[tokio::test]
async fn without_a_token_only_saving_is_missing() {
    let site = Site::start("notoken", quick()).await;
    let list = site.json("/api/saves").await;
    assert_eq!(list, json!({"proton": "not_set_up", "saves": []}));
    let origin = format!("https://{}", site.host);
    let body = json!({"camera": 1, "start": START, "end": END}).to_string();
    let answer = site.post("/api/saves", Some(TOKEN), &origin, &body).await;
    assert_eq!(answer, (503, json!({"error": "not_set_up"})));
    let mut page = site.play(FIRST).await;
    page.credit(1000.0).await;
    assert_eq!(page.finish().await, 1000);
}

#[tokio::test]
async fn an_uploader_that_is_missing_or_refuses_is_tried_again() {
    for (name, token) in [
        ("away", fake::TOKEN),
        ("refuses", "another-token-of-enough-length-too"),
    ] {
        let proton = FakeProton::start(&format!("full-{name}")).await;
        let host = if name == "away" {
            "127.0.0.1:9"
        } else {
            &proton.host
        };
        let name = format!("save-{name}");
        let site = Site::start_with(&name, quick(), Some((host, token)), |_| {});
        let t = Setup {
            site: site.await,
            proton,
        };
        let id = t.save(1, START, END).await;
        assert_eq!(t.wait(&id, "retrying").await["error"], "uploader");
        assert_eq!(t.site.json("/api/saves").await["proton"], "unreachable");
        assert_eq!(t.site.fake.count(0x79), 0);
        assert_eq!(t.proton.state(), json!({}));
    }
}

/// A name is part of a file's name only from the moment a save was asked for.
#[tokio::test]
async fn renaming_a_camera_changes_no_save_that_exists() {
    let t = Setup::new("rename").await;
    let own = format!("https://{}", t.site.host);
    let rename = async |name: &str| {
        let body = json!({ "name": name }).to_string();
        let path = "/api/cameras/1/name";
        assert_eq!(t.site.post(path, Some(TOKEN), &own, &body).await.0, 200);
    };
    let done = t.save(1, START, END).await;
    t.wait(&done, "saved").await;
    t.proton.uploads(&["network"]);
    let waiting = t.save(1, START, "2026-12-10T08:00:05").await;
    t.wait(&waiting, "retrying").await;

    rename("../../--help <b>").await;
    assert_eq!(t.save(1, START, END).await, done, "still the same save");
    t.now(&waiting, "retry").await;
    t.wait(&waiting, "saved").await;
    let new = t.save(1, START, "2026-12-10T08:00:06").await;
    t.wait(&new, "saved").await;

    let mut names: Vec<_> = t.proton.files().into_iter().map(|f| f.0).collect();
    names.sort();
    let mut want = vec![
        format!("2026-12-10_08-00-00_Front-door_{done}.mp4"),
        format!("2026-12-10_08-00-00_Front-door_{waiting}.mp4"),
        format!("2026-12-10_08-00-00_help-b_{new}.mp4"),
    ];
    want.sort();
    assert_eq!(names, want);
    let health = t.site.json("/api/health").await["saves"].clone();
    assert_eq!(health["proton"], "connected");
    assert_eq!(
        (&health["waiting"], &health["oldest_ago"]),
        (&json!(0), &Value::Null)
    );
    assert!(health["last_saved_ago"].as_u64().unwrap() < 10);
    t.assert_clean().await;
}
