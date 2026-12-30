//! Turns a recording's frames into an ordinary MP4 file, in memory.
//!
//! This is done here rather than in the uploader so that ffmpeg, which reads whatever
//! the DVR sends, never runs where the Proton session is.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::process::{Child, ChildStdin};
use tokio::time::timeout;

use crate::ffmpeg::ffmpeg;
use crate::pages::one_line;
use crate::problem::Problem;
use crate::replay::even_times;
use crate::stream::{log_stderr, FAST_PROBE};

const FFMPEG_WAIT: Duration = Duration::from_secs(60);

/// A file being made. Dropping it kills ffmpeg.
pub struct Film {
    path: PathBuf,
    ffmpeg: Child,
    stdin: ChildStdin,
}

fn failed(what: &str) -> Problem {
    eprintln!("could not make a file: {what}");
    Problem::Processing
}

impl Film {
    /// `rate` is in frames a second.
    pub fn start(dir: &Path, rate: u32) -> Result<Self, Problem> {
        let path = dir.join("video.mp4");
        let mut ffmpeg = ffmpeg()
            .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "h264"])
            .args(["-framerate", &rate.to_string()])
            .args(FAST_PROBE)
            .args(["-i", "pipe:0", "-an", "-c:v", "copy"])
            .args(["-bsf:v", &even_times(rate)])
            // The same video must always make the same file, so that Proton's tool can
            // tell that it is already there.
            .args(["-fflags", "+bitexact", "-movflags", "+faststart"])
            .args(["-f", "mp4"])
            .arg(&path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| failed(&format!("cannot start ffmpeg: {e}")))?;
        if let Some(stderr) = ffmpeg.stderr.take() {
            // This one is never told the DVR's address or password.
            log_stderr(stderr, "save".into(), one_line);
        }
        let stdin = ffmpeg.stdin.take();
        let stdin = stdin.ok_or_else(|| failed("ffmpeg has no input"))?;
        Ok(Film {
            path,
            ffmpeg,
            stdin,
        })
    }

    pub async fn add(&mut self, picture: &[u8]) -> Result<(), Problem> {
        let written = timeout(FFMPEG_WAIT, self.stdin.write_all(picture)).await;
        written
            .map_err(|_| Problem::Timeout)?
            .map_err(|e| failed(&format!("ffmpeg stopped reading: {e}")))
    }

    /// Completes the file, and returns where it is.
    pub async fn finish(mut self) -> Result<PathBuf, Problem> {
        drop(self.stdin);
        let status = timeout(FFMPEG_WAIT, self.ffmpeg.wait()).await;
        let status = status.map_err(|_| Problem::Timeout)?;
        if !status.is_ok_and(|s| s.success()) {
            return Err(failed("ffmpeg failed"));
        }
        Ok(self.path)
    }
}
