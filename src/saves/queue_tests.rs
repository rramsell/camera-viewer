//! The queue on its own, with time that passes at once and a scripted courier.

use std::collections::VecDeque;
use std::path::PathBuf;

use super::*;
use crate::dvr::fake::at;

#[derive(Clone, Copy)]
enum Act {
    Saved,
    Fail(Problem),
    /// Stays there until cancelled.
    Fetch,
    Upload,
    /// Sends one part and then fails.
    Part(Problem),
    Panic,
}

struct Script {
    acts: Mutex<VecDeque<Act>>,
    /// When each attempt began, and with what job.
    calls: Mutex<Vec<(Instant, Job)>>,
    proton: Mutex<Proton>,
    asked: Mutex<u32>,
}

impl Courier for Arc<Script> {
    fn deliver<'a>(&'a self, job: Job, report: Reporter<'a>) -> BoxFuture<'a, Result<(), Problem>> {
        async move {
            self.calls.lock().unwrap().push((Instant::now(), job));
            report(Report::Fetching);
            let act = self.acts.lock().unwrap().pop_front();
            match act.unwrap_or(Act::Saved) {
                Act::Saved => Ok(()),
                Act::Fail(p) => Err(p),
                Act::Fetch => std::future::pending().await,
                Act::Upload => {
                    report(Report::Uploading);
                    std::future::pending().await
                }
                Act::Part(p) => {
                    let file = "part1.mp4".into();
                    report(Report::Sent {
                        file,
                        reached: 7,
                        missing: 0,
                    });
                    Err(p)
                }
                Act::Panic => panic!("on purpose"),
            }
        }
        .boxed()
    }

    fn proton(&self) -> BoxFuture<'_, Proton> {
        *self.asked.lock().unwrap() += 1;
        let proton = *self.proton.lock().unwrap();
        async move { proton }.boxed()
    }
}

struct Test {
    saves: Arc<Saves>,
    script: Arc<Script>,
    dir: PathBuf,
}

impl Drop for Test {
    fn drop(&mut self) {
        self.saves.flush();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Test {
    fn new(name: &str, acts: &[Act]) -> Self {
        let dir = std::env::temp_dir().join(format!("cv-queue-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self::reopen(dir, acts)
    }

    fn reopen(dir: PathBuf, acts: &[Act]) -> Self {
        let script = Arc::new(Script {
            acts: Mutex::new(acts.iter().copied().collect()),
            calls: Mutex::default(),
            proton: Mutex::new(Proton::Connected),
            asked: Mutex::default(),
        });
        let path = dir.join("saves.json");
        let started = Instant::now();
        let clock = move || 1_000_000 + started.elapsed().as_secs();
        let courier = Box::new(script.clone());
        let saves = Saves::build(path.to_str().unwrap(), Some(courier), Box::new(clock), 42);
        tokio::spawn(saves.clone().run());
        Test { saves, script, dir }
    }

    /// Adds a recording that starts this many minutes after midnight.
    fn add(&self, minute: i64) -> Result<Job, Refusal> {
        let start = at("2026-12-10T00:00:00") + time::Duration::minutes(minute);
        let end = start + time::Duration::seconds(30);
        // From several devices, since one may not fill the queue.
        let by = format!("device {}", minute % 3);
        self.saves.add(1, "Front door", (start, end), true, &by)
    }

    fn job(&self, id: &str) -> Job {
        let queue = self.saves.lock();
        queue.jobs.iter().find(|j| j.id == id).unwrap().clone()
    }

    /// Lets the worker run, and this much time pass.
    async fn pass(&self, time: Duration) {
        tokio::time::sleep(time + Duration::from_millis(5)).await;
    }

    fn calls(&self) -> usize {
        self.script.calls.lock().unwrap().len()
    }
}

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);

#[test]
fn waits_are_random_and_their_limit_doubles_up_to_an_hour() {
    for (failures, limit) in [
        (1, 30),
        (2, 60),
        (3, 120),
        (7, 1920),
        (8, 3600),
        (500, 3600),
    ] {
        let limit = Duration::from_secs(limit);
        let mut jitter = Jitter::new(9);
        let waits: Vec<_> = (0..2000).map(|_| jitter.wait(failures)).collect();
        assert!(waits.iter().all(|w| *w <= limit && *w > Duration::ZERO));
        // Spread evenly over all of it.
        for tenth in 0..10 {
            let part = limit * tenth / 10..limit * (tenth + 1) / 10;
            let count = waits.iter().filter(|w| part.contains(*w)).count();
            assert!((120..280).contains(&count), "{count} in tenth {tenth}");
        }
    }
    let mut same = (Jitter::new(5), Jitter::new(5));
    assert_eq!(same.0.wait(3), same.1.wait(3));
}

#[test]
fn file_names_are_safe_whatever_the_camera_is_called() {
    for (name, want) in [
        ("Front door", "Front-door"),
        ("../../etc/passwd", "etc-passwd"),
        ("--help", "help"),
        ("$(reboot); rm -rf /", "reboot-rm-rf"),
        ("a\nb\0c\\d'e\"f", "a-b-c-d-e-f"),
        ("Café 🎥", "Caf"),
        ("🎥", "Camera-3"),
        ("", "Camera-3"),
        ("<img src=x>", "img-src-x"),
    ] {
        let label = label(name, 3);
        assert_eq!(label, want);
        let mut job = example(State::Queued);
        job.label = label;
        assert!(crate::uploader::framing::safe_name(&job.file_name(true)));
    }
    let long = label(&"x y".repeat(300), 1);
    assert!(long.len() <= 40 && !long.ends_with('-'));
}

fn example(state: State) -> Job {
    Job {
        id: "0a1b2c3d".into(),
        camera: 1,
        label: "Front-door".into(),
        start: at("2026-12-10T08:00:00"),
        end: at("2026-12-10T08:01:00"),
        whole: true,
        state,
        error: None,
        attempts: 0,
        created: 5,
        updated: 5,
        failing_since: None,
        files: Vec::new(),
        reached: None,
        breaks: Vec::new(),
        missing: 0,
        by: String::new(),
        mismatches: 0,
        seen_end: None,
        due: None,
    }
}

#[test]
fn file_names() {
    let mut job = example(State::Queued);
    let base = "2026-12-10_08-00-00_Front-door_0a1b2c3d";
    assert_eq!(job.file_name(false), format!("{base}.mp4"));
    assert_eq!(job.file_name(true), format!("{base}_part1.mp4"));
    job.files.push(job.file_name(true));
    assert_eq!(job.file_name(false), format!("{base}_part2.mp4"));
    // The same file twice in a row under this name is not ours: use another, but not
    // endlessly.
    let mut names = Vec::new();
    job.files.clear();
    for mismatches in 0..20 {
        job.mismatches = mismatches;
        names.push(job.file_name(false));
    }
    names.dedup();
    let copies = ["", "-2", "-3"].map(|c| format!("{base}{c}.mp4"));
    assert_eq!(names, copies);
}

#[tokio::test(start_paused = true)]
async fn failures_are_retried_for_ever_with_growing_waits() {
    let problems = [
        Problem::Network,
        Problem::Unknown,
        Problem::Timeout,
        Problem::RateLimited,
    ];
    let acts: Vec<_> = (0..60).map(|i| Act::Fail(problems[i % 4])).collect();
    let test = Test::new("backoff", &acts);
    let id = test.add(1).unwrap().id;
    let mut attention = None;
    for hour in 0..200 {
        test.pass(HOUR).await;
        let job = test.job(&id);
        let view = job.view((test.saves.clock)(), &test.saves.lock());
        if view.needs_attention {
            attention.get_or_insert(hour);
        }
        if job.state == State::Saved {
            break;
        }
        assert_eq!(view.state, State::Retrying);
        assert!(view.retry_in.unwrap() <= 3600);
    }
    let job = test.job(&id);
    assert_eq!(
        (job.state, job.error, job.attempts),
        (State::Saved, None, 0)
    );
    assert_eq!(
        attention,
        Some(23),
        "asks for attention after a day, and goes on"
    );
    let calls = test.script.calls.lock().unwrap();
    assert_eq!(calls.len(), 61);
    let waits: Vec<_> = calls.windows(2).map(|w| w[1].0 - w[0].0).collect();
    for (n, wait) in waits.iter().enumerate() {
        let limit = Duration::from_secs(30 << n.min(7)).min(HOUR);
        assert!(
            *wait <= limit + Duration::from_millis(5),
            "wait {n} is {wait:?}"
        );
    }
    assert!(waits.iter().any(|w| *w > HOUR / 2));
}

#[tokio::test(start_paused = true)]
async fn a_failing_job_does_not_hold_up_others() {
    let test = Test::new("others", &[Act::Fail(Problem::Unknown), Act::Panic]);
    let ids = [1, 2, 3].map(|m| test.add(m).unwrap().id);
    test.pass(Duration::ZERO).await;
    let states = ids.each_ref().map(|id| test.job(id).state);
    assert_eq!(states, [State::Retrying, State::Retrying, State::Saved]);
    test.pass(MINUTE).await;
    assert!(ids.iter().all(|id| test.job(id).state == State::Saved));
}

#[tokio::test(start_paused = true)]
async fn signed_out_pauses_everything_until_signed_in() {
    let test = Test::new("signedout", &[Act::Fail(Problem::SignedOut)]);
    *test.script.proton.lock().unwrap() = Proton::SignedOut;
    let first = test.add(1).unwrap().id;
    let second = test.add(2).unwrap().id;
    test.pass(HOUR).await;
    let third = test.add(3).unwrap();
    assert_eq!(
        (third.state, third.error),
        (State::Paused, Some(Problem::SignedOut))
    );
    assert_eq!(test.job(&second).state, State::Paused);
    assert_eq!(test.saves.view().proton, Proton::SignedOut);
    // Trying one now only looks again.
    let asked = *test.script.asked.lock().unwrap();
    assert_eq!(test.saves.retry(&first, "x").unwrap().state, State::Paused);
    test.pass(Duration::ZERO).await;
    assert!(*test.script.asked.lock().unwrap() > asked);
    assert_eq!(test.calls(), 1, "nothing is fetched meanwhile");

    *test.script.proton.lock().unwrap() = Proton::Connected;
    test.pass(SIGNED_OUT).await;
    for id in [first, second, third.id] {
        assert_eq!(test.job(&id).state, State::Saved);
    }
}

#[tokio::test(start_paused = true)]
async fn a_full_account_is_tried_again_every_hour() {
    let full = Act::Fail(Problem::Full);
    let test = Test::new("full", &[full, full, full]);
    let id = test.add(1).unwrap().id;
    let other = test.add(2).unwrap().id;
    test.pass(MINUTE * 59).await;
    assert_eq!(test.calls(), 1);
    let view = test.saves.view();
    assert_eq!(view.saves[1].state, State::Paused);
    assert_eq!(view.saves[1].error, Some(Problem::Full));
    assert!(view.saves[1].retry_in.unwrap() <= 60);
    test.pass(MINUTE).await;
    assert_eq!(test.calls(), 2);
    test.pass(HOUR * 2).await;
    assert_eq!(test.job(&id).state, State::Saved);
    assert_eq!(test.job(&other).state, State::Saved);
}

#[tokio::test(start_paused = true)]
async fn a_recording_that_is_gone_fails_for_good_but_can_be_tried_again() {
    let test = Test::new("gone", &[Act::Fail(Problem::Gone)]);
    let id = test.add(1).unwrap().id;
    test.pass(HOUR * 48).await;
    let job = test.job(&id);
    assert_eq!((job.state, job.error), (State::Failed, Some(Problem::Gone)));
    assert_eq!(test.calls(), 1);
    assert_eq!(
        test.add(1).unwrap().id,
        id,
        "the same job, so the same file name"
    );
    test.pass(Duration::ZERO).await;
    assert_eq!(test.job(&id).state, State::Saved);
}

#[tokio::test(start_paused = true)]
async fn a_growing_recording_is_looked_at_again_without_counting_as_failed() {
    let growing = Act::Fail(Problem::Growing);
    let test = Test::new("growing", &[growing, growing]);
    let id = test.add(1).unwrap().id;
    test.pass(Duration::ZERO).await;
    let job = test.job(&id);
    assert_eq!(
        (job.state, job.attempts, job.failing_since),
        (State::Queued, 0, None)
    );
    test.pass(GROWING * 2).await;
    assert_eq!(test.job(&id).state, State::Saved);
}

#[tokio::test(start_paused = true)]
async fn asking_twice_gives_the_same_job() {
    let test = Test::new("twice", &[Act::Fetch]);
    let first = test.add(1).unwrap();
    test.pass(Duration::ZERO).await;
    let again = test.add(1).unwrap();
    assert_eq!(
        (again.id.as_str(), again.state),
        (first.id.as_str(), State::Fetching)
    );
    test.saves.cancel(&first.id);
    test.add(1).unwrap();
    test.pass(Duration::ZERO).await;
    let done = test.add(1).unwrap();
    assert_eq!((done.id, done.state), (first.id, State::Saved));
    assert_eq!(test.saves.lock().jobs.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_queue_and_its_history_have_limits() {
    let test = Test::new("limits", &[Act::Fetch]);
    let first = test.add(0).unwrap().id;
    for minute in 1..100 {
        test.add(minute).unwrap();
    }
    assert_eq!(test.add(100), Err(Refusal::QueueFull));
    assert!(test.add(50).is_ok(), "one that is there already");
    test.pass(Duration::ZERO).await;
    test.saves.cancel(&first);
    assert!(test.add(100).is_ok());
    assert_eq!(test.add(0), Err(Refusal::QueueFull), "nor by reviving one");
    for minute in 101..500 {
        test.pass(Duration::from_secs(1)).await;
        test.add(minute).unwrap();
    }
    test.pass(MINUTE).await;
    let queue = test.saves.lock();
    assert_eq!(queue.jobs.len(), MAX_FINISHED);
    let newest = at("2026-12-10T08:19:00");
    assert_eq!(
        queue.jobs.last().unwrap().start,
        newest,
        "the oldest are forgotten"
    );
}

#[tokio::test(start_paused = true)]
async fn one_device_cannot_fill_the_queue() {
    let test = Test::new("one", &[Act::Fetch]);
    let add = |minute: i64, by: &str| {
        let start = at("2026-12-10T00:00:00") + time::Duration::minutes(minute);
        let end = start + time::Duration::seconds(30);
        test.saves.add(1, "Front door", (start, end), true, by)
    };
    for minute in 0..40 {
        add(minute, "lost").unwrap();
    }
    assert_eq!(add(40, "lost"), Err(Refusal::QueueFull));
    let mine = add(40, "mine").unwrap().id;
    // Nor by asking again for what is done.
    test.saves.cancel(&mine);
    let again = test.saves.retry(&mine, "lost");
    assert_eq!(again, Err(Refusal::QueueFull));
    assert!(test.saves.retry(&mine, "mine").is_ok());
    // It can still ask for a try of what is waiting.
    test.pass(Duration::ZERO).await;
    let waiting = test.saves.lock().jobs[5].id.clone();
    assert!(test.saves.retry(&waiting, "lost").is_ok());
}

#[tokio::test(start_paused = true)]
async fn a_save_within_one_that_is_waiting_is_refused() {
    let test = Test::new("within", &[Act::Fetch]);
    let add = |camera, from, to| {
        let time = |t: &str| at(&format!("2026-12-10T08:{t}"));
        let range = (time(from), time(to));
        test.saves.add(camera, "Front door", range, false, "x")
    };
    let long = add(1, "00:00", "10:00").unwrap().id;
    for (from, to) in [("00:00", "05:00"), ("05:00", "10:00"), ("03:00", "04:00")] {
        assert_eq!(add(1, from, to), Err(Refusal::AlreadyWaiting));
    }
    test.pass(Duration::ZERO).await;
    assert_eq!(test.job(&long).state, State::Fetching);
    assert_eq!(add(1, "03:00", "04:00"), Err(Refusal::AlreadyWaiting));
    assert!(add(2, "03:00", "04:00").is_ok(), "another camera");
    assert!(add(1, "09:00", "11:00").is_ok(), "not all of it");
    assert_eq!(add(1, "00:00", "10:00").unwrap().id, long, "the same one");
    test.saves.cancel(&long);
    assert!(add(1, "03:00", "04:00").is_ok(), "not waiting any more");
}

#[tokio::test(start_paused = true)]
async fn cancelling_works_at_every_stage() {
    let stages = [
        (Act::Fetch, State::Fetching),
        (Act::Upload, State::Uploading),
        (Act::Fail(Problem::Network), State::Retrying),
        (Act::Fail(Problem::Growing), State::Queued),
        (Act::Fail(Problem::Full), State::Paused),
    ];
    for (n, (act, state)) in stages.into_iter().enumerate() {
        let test = Test::new(&format!("cancel{n}"), &[act]);
        let id = test.add(1).unwrap().id;
        test.pass(Duration::ZERO).await;
        assert_eq!(test.job(&id).state, state);
        let job = test.saves.cancel(&id).unwrap();
        assert_eq!(job.state, State::Cancelled);
        let sent = (state == State::Uploading).then_some(Problem::Unknown);
        assert_eq!(job.error, sent, "it may have arrived");
        // It stays cancelled, and the next one has its turn at once.
        let next = test.add(2).unwrap().id;
        test.pass(HOUR * 3).await;
        assert_eq!(test.job(&id).state, State::Cancelled);
        assert_eq!(test.job(&next).state, State::Saved);
        assert_eq!(test.calls(), 2);
        // One that is done cannot be cancelled.
        assert_eq!(test.saves.cancel(&next).unwrap().state, State::Saved);
        assert_eq!(test.saves.cancel("nonsense"), None);
    }
}

#[tokio::test(start_paused = true)]
async fn parts_that_arrived_are_not_sent_again() {
    let test = Test::new("parts", &[Act::Part(Problem::Network)]);
    let id = test.add(1).unwrap().id;
    test.pass(MINUTE).await;
    let calls = test.script.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].1.reached, Some(7));
    assert_eq!(calls[1].1.files, ["part1.mp4"]);
    drop(calls);
    assert_eq!(test.job(&id).state, State::Saved);
}

#[tokio::test(start_paused = true)]
async fn a_restart_carries_on_from_every_state() {
    let all = [
        State::Queued,
        State::Fetching,
        State::Uploading,
        State::Saved,
        State::Retrying,
        State::Paused,
        State::Failed,
        State::Cancelled,
    ];
    let dir = Test::new("restart", &[]).dir.clone();
    std::fs::create_dir_all(&dir).unwrap();
    let jobs: Vec<Job> = all
        .iter()
        .enumerate()
        .map(|(n, state)| Job {
            id: format!("{n}"),
            start: at("2026-12-10T08:00:00") + time::Duration::minutes(n as i64),
            files: vec!["part1.mp4".into()],
            reached: Some(3),
            ..example(*state)
        })
        .map(|job| Job {
            end: job.start + time::Duration::seconds(9),
            ..job
        })
        .collect();
    let stored = Stored { version: 1, jobs };
    std::fs::write(
        dir.join("saves.json"),
        serde_json::to_string(&stored).unwrap(),
    )
    .unwrap();
    let test = Test::reopen(dir, &[]);
    for (n, state) in all.iter().enumerate() {
        let now = test.job(&n.to_string()).state;
        assert_eq!(
            now,
            if state.finished() {
                *state
            } else {
                State::Queued
            }
        );
    }
    test.pass(MINUTE).await;
    assert_eq!(test.calls(), 5);
    assert!(test
        .script
        .calls
        .lock()
        .unwrap()
        .iter()
        .all(|c| c.1.reached == Some(3)));
    for (n, state) in all.iter().enumerate() {
        let now = test.job(&n.to_string()).state;
        assert_eq!(
            now,
            if state.finished() {
                *state
            } else {
                State::Saved
            }
        );
    }
    // And what is on disk is what is in memory.
    test.saves.flush();
    let path = test.dir.join("saves.json");
    let again = load(path.to_str().unwrap());
    assert_eq!(again, test.saves.lock().jobs);
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_list_is_set_aside() {
    let dir = Test::new("bad", &[]).dir.clone();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("saves.json"), "{\"version\":1,\"jobs\":[{").unwrap();
    let test = Test::reopen(dir, &[]);
    assert!(test.saves.lock().jobs.is_empty());
    assert!(test.dir.join("saves.json.bad").exists());
    test.add(1).unwrap();
}
