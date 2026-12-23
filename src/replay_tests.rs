use super::*;
use crate::dvr::clock::parse_time;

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

#[test]
fn ranges() {
    let parse = |start: &str, end: &str| {
        let (start, end) = (start.to_string(), end.to_string());
        Range { start, end }.parse()
    };
    let (a, b) = ("2026-12-10T08:00:00", "2026-12-10T08:01:00");
    assert_eq!(parse(a, b), parse_time(a).zip(parse_time(b)));
    assert!(parse(a, a).is_some());
    assert!(parse(b, a).is_none());
    assert!(parse(a, "2026-12-11T08:00:00").is_some());
    assert!(parse(a, "2026-12-11T08:00:01").is_none());
    assert!(parse("now", b).is_none());
}

#[test]
fn messages_the_page_may_send() {
    let until = |text: &str| match serde_json::from_str(text) {
        Ok(Request::Credit { until }) => Some(until),
        Err(_) => None,
    };
    assert_eq!(until(r#"{"type":"credit","until":42.5}"#), Some(42.5));
    for bad in [
        r#"{"type":"credit"}"#,
        r#"{"type":"credit","until":"9"}"#,
        r#"{"type":"credit","until":null}"#,
        r#"{"type":"credit","until":1,"more":2}"#,
        r#"{"type":"reboot","until":1}"#,
        "[]",
        "",
    ] {
        assert_eq!(until(bad), None, "{bad}");
    }
}

/// Every way a playback ends drops its future, and ffmpeg with it.
#[tokio::test]
async fn dropping_ffmpeg_ends_it() {
    let cfg = Arc::new(Config::from_lookup(|_| None));
    let mut child = spawn_ffmpeg(&cfg, 1, 15).expect("ffmpeg is installed");
    let (_stdin, mut stdout) = (child.stdin.take(), child.stdout.take().unwrap());
    let mut byte = [0];
    let running = timeout(Duration::from_millis(300), stdout.read(&mut byte)).await;
    assert!(running.is_err(), "it waits for input");
    drop(child);
    let ended = timeout(Duration::from_secs(5), stdout.read(&mut byte)).await;
    assert_eq!(ended.expect("it has ended").unwrap(), 0);
}
