//! One recording, or part of one, to be saved. Only this description is ever kept.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use time::PrimitiveDateTime;
use tokio::time::Instant;

use crate::dvr::clock::{format_time, text};
use crate::problem::Problem;

/// The first wait after a failure is up to this long, then twice as long each time.
const FIRST_WAIT: Duration = Duration::from_secs(30);
const LONGEST_WAIT: Duration = Duration::from_secs(3600);
/// Longest camera name in a file name.
const MAX_LABEL: usize = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Queued,
    Fetching,
    Uploading,
    Saved,
    Retrying,
    Paused,
    Failed,
    Cancelled,
}

impl State {
    pub fn finished(self) -> bool {
        matches!(self, State::Saved | State::Failed | State::Cancelled)
    }

    pub fn active(self) -> bool {
        matches!(self, State::Fetching | State::Uploading)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Job {
    /// Random, and part of the file name, so that sending a file twice is harmless.
    pub id: String,
    pub camera: u32,
    /// The camera's name when this was asked for, as it goes in the file name.
    pub label: String,
    #[serde(with = "text")]
    pub start: PrimitiveDateTime,
    #[serde(with = "text")]
    pub end: PrimitiveDateTime,
    /// All of a recording was asked for, so if it is still growing, take the rest too.
    pub whole: bool,
    pub state: State,
    pub error: Option<Problem>,
    /// Failures in a row.
    pub attempts: u32,
    /// Seconds since 1970, as are the others.
    pub created: u64,
    pub updated: u64,
    pub failing_since: Option<u64>,
    /// The parts that Proton has, by file name.
    pub files: Vec<String>,
    /// The time of the last frame in them, in the DVR's microseconds.
    pub reached: Option<u64>,
    /// Breaks in the recording that were there both times it was read, by their time.
    pub breaks: Vec<u64>,
    /// How much video those leave out of the parts that Proton has, in milliseconds.
    #[serde(default)]
    pub missing: u64,
    /// The device that asked for it, by its public name.
    #[serde(default)]
    pub by: String,
    /// How often Proton listed something else under this name.
    pub mismatches: u32,
    /// Where the recording ended when last looked at, while it may be growing.
    #[serde(skip)]
    pub seen_end: Option<PrimitiveDateTime>,
    /// Not to be tried before this.
    #[serde(skip)]
    pub due: Option<Instant>,
}

impl Job {
    /// Whether all of this range is in it.
    pub fn holds(&self, camera: u32, start: PrimitiveDateTime, end: PrimitiveDateTime) -> bool {
        self.camera == camera && self.start <= start && end <= self.end
    }

    /// Forgets what was sent, so that all of it is sent anew. The name stays the same, so
    /// Proton's tool skips a file that is still there.
    pub fn start_over(&mut self, now: u64) {
        self.files.clear();
        self.reached = None;
        self.breaks.clear();
        self.missing = 0;
        self.created = now;
    }

    /// The name for its next file. `split` says whether there is more than one.
    pub fn file_name(&self, split: bool) -> String {
        let start = format_time(self.start).replace(':', "-").replace('T', "_");
        let mut name = format!("{start}_{}_{}", self.label, self.id);
        // Something else has this name and nothing may be overwritten, so use another.
        // Only twice, in case it is the listing that is wrong.
        let copy = (self.mismatches / 2).min(2);
        if copy > 0 {
            name += &format!("-{}", copy + 1);
        }
        if split || !self.files.is_empty() {
            name += &format!("_part{}", self.files.len() + 1);
        }
        name + ".mp4"
    }
}

/// A camera's name with only what is safe in any file name.
pub fn label(name: &str, camera: u32) -> String {
    let safe = |c: char| if c.is_ascii_alphanumeric() { c } else { '-' };
    let name: String = name.chars().map(safe).collect();
    let words: Vec<_> = name.split('-').filter(|w| !w.is_empty()).collect();
    let mut label = words.join("-");
    label.truncate(MAX_LABEL);
    match label.trim_end_matches('-') {
        "" => format!("Camera-{camera}"),
        label => label.to_string(),
    }
}

/// Random waits, so that many clients do not all come back at the same moment.
pub struct Jitter(u64);

impl Jitter {
    pub fn new(seed: u64) -> Self {
        Jitter(seed | 1)
    }

    /// How long to wait after this many failures in a row: anything up to a limit
    /// that doubles each time.
    pub fn wait(&mut self, failures: u32) -> Duration {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        let doubled = FIRST_WAIT * 2u32.pow(failures.saturating_sub(1).min(10));
        let limit = doubled.min(LONGEST_WAIT).as_millis();
        let wait = u128::from(self.0 >> 1) % limit;
        Duration::from_millis(u64::try_from(wait).unwrap_or(0) + 1)
    }
}
