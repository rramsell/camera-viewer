use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use tokio::process::Command;
use tokio::sync::watch;

use crate::config::{Config, Quality};
use crate::health::Running;
use crate::stream::{redact, rtsp_url, FAST_PROBE, RTSP_INPUT};
use crate::{auth, AppState};

const MAX_AGE: Duration = Duration::from_secs(20);
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(12);
const FIRST_IMAGE_WAIT: Duration = Duration::from_secs(10);

#[derive(Clone)]
struct Image {
    jpeg: Bytes,
    taken: Instant,
}

/// One camera's latest image. Waiting requests are woken as soon as it is stored.
struct Slot {
    image: watch::Sender<Option<Image>>,
    refreshing: AtomicBool,
    /// Why the last attempt failed, unless one has worked since.
    trouble: Mutex<Option<(Instant, String)>>,
}

impl Slot {
    fn new() -> Self {
        Slot {
            image: watch::Sender::new(None),
            refreshing: AtomicBool::new(false),
            trouble: Mutex::new(None),
        }
    }

    fn current(&self) -> Option<Image> {
        self.image.borrow().clone()
    }

    fn store(&self, jpeg: Vec<u8>) {
        *self.trouble.lock().unwrap() = None;
        self.image.send_replace(Some(Image {
            jpeg: Bytes::from(jpeg),
            taken: Instant::now(),
        }));
    }

    /// Waits up to `limit` for the first image to be stored.
    async fn wait_for_image(&self, limit: Duration) -> Option<Bytes> {
        let mut rx = self.image.subscribe();
        let image = tokio::time::timeout(limit, rx.wait_for(Option::is_some))
            .await
            .ok()?
            .ok()?;
        image.as_ref().map(|i| i.jpeg.clone())
    }
}

/// Recent still images per camera, served instantly and refreshed in the background.
pub struct Snapshots {
    slots: HashMap<u32, Arc<Slot>>,
}

impl Snapshots {
    pub fn new(cameras: &[u32]) -> Self {
        Snapshots {
            slots: cameras
                .iter()
                .map(|&c| (c, Arc::new(Slot::new())))
                .collect(),
        }
    }

    /// Returns the latest image, starting a refresh if it has gone stale.
    async fn latest(&self, cfg: &Arc<Config>, cam: u32) -> Option<Bytes> {
        let slot = self.slots.get(&cam)?;
        let current = slot.current();
        if current
            .as_ref()
            .is_none_or(|i| i.taken.elapsed() >= MAX_AGE)
        {
            tokio::spawn(refresh(cfg.clone(), slot.clone(), cam));
        }
        match current {
            Some(image) => Some(image.jpeg),
            None => slot.wait_for_image(FIRST_IMAGE_WAIT).await,
        }
    }

    /// A picture that did not come from the DVR.
    #[cfg(test)]
    pub fn put(&self, cam: u32, jpeg: Vec<u8>) {
        self.slots[&cam].store(jpeg);
    }

    /// When a camera's picture was taken, and what went wrong since. Asks the DVR
    /// for nothing.
    pub fn health(&self, cam: u32) -> (Option<Instant>, Option<(Instant, String)>) {
        self.slots.get(&cam).map_or((None, None), |slot| {
            let taken = slot.current().map(|i| i.taken);
            (taken, slot.trouble.lock().unwrap().clone())
        })
    }

    pub fn warm_up(&self, cfg: &Arc<Config>) {
        for (&cam, slot) in &self.slots {
            tokio::spawn(refresh(cfg.clone(), slot.clone(), cam));
        }
    }
}

async fn refresh(cfg: Arc<Config>, slot: Arc<Slot>, cam: u32) {
    if slot.refreshing.swap(true, Ordering::AcqRel) {
        return;
    }

    let url = rtsp_url(&cfg, cam, Quality::Sub);
    let mut args = vec!["-hide_banner", "-loglevel", "error"];
    args.extend(RTSP_INPUT);
    args.extend(FAST_PROBE);
    args.extend([
        "-i",
        &url,
        "-frames:v",
        "1",
        "-vf",
        "scale=640:-2",
        "-q:v",
        "4",
        "-f",
        "image2",
        "-c:v",
        "mjpeg",
        "pipe:1",
    ]);
    let counted = Running::new();
    let output = tokio::time::timeout(
        CAPTURE_TIMEOUT,
        Command::new("ffmpeg")
            .args(&args)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await;

    drop(counted);
    slot.refreshing.store(false, Ordering::Release);
    let failed = match output {
        Ok(Ok(out)) if out.status.success() && !out.stdout.is_empty() => {
            slot.store(out.stdout);
            return;
        }
        Ok(Ok(out)) => {
            let err = String::from_utf8_lossy(&out.stderr);
            let reason = err.lines().last().unwrap_or("no image");
            format!("({}): {}", out.status, redact(reason, &cfg))
        }
        Ok(Err(e)) => format!("could not run ffmpeg: {e}"),
        Err(_) => "timed out".into(),
    };
    eprintln!("camera {cam}: snapshot failed: {failed}");
    *slot.trouble.lock().unwrap() = Some((Instant::now(), failed));
}

pub async fn handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(cam): Path<u32>,
) -> Response {
    if !auth::is_authed(&state, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if !state.cfg.cameras.contains(&cam) {
        return StatusCode::NOT_FOUND.into_response();
    }
    match state.snapshots.latest(&state.cfg, cam).await {
        Some(jpeg) => (
            [
                (header::CONTENT_TYPE, "image/jpeg"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            jpeg,
        )
            .into_response(),
        None => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn waiter_wakes_as_soon_as_image_arrives() {
        let slot = Arc::new(Slot::new());
        let writer = slot.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            writer.store(b"jpeg".to_vec());
        });
        let started = Instant::now();
        let image = slot.wait_for_image(Duration::from_secs(5)).await;
        let waited = started.elapsed();
        assert_eq!(image.as_deref(), Some(&b"jpeg"[..]));
        assert!(waited < Duration::from_millis(100), "waited {waited:?}");
    }

    #[tokio::test]
    async fn waiter_gives_up_after_limit() {
        let slot = Slot::new();
        assert!(slot
            .wait_for_image(Duration::from_millis(20))
            .await
            .is_none());
    }

    #[tokio::test]
    async fn stored_image_is_returned_without_waiting() {
        let slot = Slot::new();
        slot.store(b"one".to_vec());
        assert_eq!(
            slot.wait_for_image(Duration::ZERO).await.as_deref(),
            Some(&b"one"[..])
        );
        slot.store(b"two".to_vec());
        assert_eq!(&slot.current().unwrap().jpeg[..], b"two");
    }
}
