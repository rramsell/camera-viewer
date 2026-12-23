//! A real uploader for tests, with `examples/fake_proton.rs` in place of Proton's tool.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use super::cli::{Cli, Limits};
use super::Uploader;

pub const TOKEN: &str = "an-invented-token-of-enough-length";

pub struct FakeProton {
    pub dir: PathBuf,
    /// Where the uploader listens.
    pub host: String,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for FakeProton {
    fn drop(&mut self) {
        self.server.abort();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Cargo builds the examples along with the tests.
fn program() -> PathBuf {
    let test = std::env::current_exe().unwrap();
    let name = format!("examples/fake_proton{}", std::env::consts::EXE_SUFFIX);
    let mut places = test.ancestors().map(|dir| dir.join(&name));
    places
        .find(|p| p.exists())
        .expect("run `cargo build --example fake_proton`")
}

/// Every file in a folder and those in it that looks like video.
pub fn video_in(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(video_in(&path));
            continue;
        }
        let data = std::fs::read(&path).unwrap_or_default();
        let has = |what: &[u8]| data.windows(what.len()).any(|w| w == what);
        // MP4's boxes, and H.264's parameter sets, keyframes and other pictures.
        let marks: [&[u8]; 7] = [
            b"ftyp",
            b"moov",
            b"mdat",
            &[0, 0, 1, 0x67],
            &[0, 0, 1, 0x65],
            &[0, 0, 1, 0x61],
            &[0, 0, 1, 0x41],
        ];
        if marks.iter().any(|m| has(m)) {
            found.push(path);
        }
    }
    found
}

impl FakeProton {
    pub async fn start(name: &str) -> Self {
        let limits = Limits {
            command: Duration::from_secs(20),
            upload: Duration::from_secs(20),
        };
        Self::with_limits(name, limits).await
    }

    pub async fn with_limits(name: &str, limits: Limits) -> Self {
        let dir = std::env::temp_dir().join(format!("cv-proton-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("spool")).unwrap();
        std::fs::create_dir_all(dir.join("session")).unwrap();
        // Left by a run that was killed.
        std::fs::write(dir.join("spool/old.mp4"), b"....ftyp").unwrap();
        let cli = Cli {
            program: program(),
            environment: vec![(
                "PROTON_DRIVE_CACHE_DIR".into(),
                dir.join("session").into_os_string(),
            )],
            limits,
        };
        let uploader = Uploader::new(TOKEN.into(), dir.join("spool"), cli);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = listener.local_addr().unwrap().to_string();
        let app = Arc::clone(&uploader).router();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        FakeProton { dir, host, server }
    }

    pub fn state(&self) -> Value {
        for _ in 0..50 {
            let text = std::fs::read_to_string(self.dir.join("session/fake.json"));
            if let Ok(state) = serde_json::from_str(&text.unwrap_or_else(|_| "{}".into())) {
                return state;
            }
        }
        panic!("the fake's state cannot be read");
    }

    pub fn set(&self, key: &str, value: Value) {
        // The tool takes the same lock, or one of the changes could be lost.
        let lock = self.dir.join("session/fake.lock");
        for _ in 0..200 {
            if std::fs::create_dir(&lock).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut state = self.state();
        state[key] = value;
        std::fs::write(self.dir.join("session/fake.json"), state.to_string()).unwrap();
        let _ = std::fs::remove_dir(&lock);
    }

    /// How the next uploads go wrong. After them, all goes well.
    pub fn uploads(&self, behaviours: &[&str]) {
        self.set("uploads", json!(behaviours));
    }

    /// Names and sizes of the files that arrived.
    pub fn files(&self) -> Vec<(String, u64)> {
        let state = self.state();
        let files = state["files"].as_object();
        let files = files.into_iter().flatten();
        files
            .map(|(name, f)| (name.clone(), f["size"].as_u64().unwrap()))
            .collect()
    }

    /// The number of pictures in every file, in order of name.
    pub fn frames(&self) -> Vec<u64> {
        let state = self.state();
        let files = state["files"].as_object().into_iter().flatten();
        files.map(|f| f.1["frames"].as_u64().unwrap()).collect()
    }

    /// How often a command was run.
    pub fn count(&self, command: &str) -> usize {
        let state = self.state();
        let calls = state["calls"].as_array().into_iter().flatten();
        calls.filter(|c| c[1] == command).count()
    }

    pub fn spool_is_empty(&self) -> bool {
        let mut left = std::fs::read_dir(self.dir.join("spool")).unwrap();
        left.next().is_none()
    }

    /// No video anywhere, and nothing asked of the tool that should not be.
    pub async fn assert_clean(&self) {
        crate::dvr::tests::eventually("the spool is empty", || self.spool_is_empty()).await;
        assert_eq!(video_in(&self.dir), Vec::<PathBuf>::new());
        assert_eq!(self.state()["leaks"], Value::Null);
    }
}
