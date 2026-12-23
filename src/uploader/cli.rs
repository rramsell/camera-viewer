//! Runs Proton's own command-line tool, `proton-drive`. Only the commands in `Command`
//! can be run, and none of them can delete, move, overwrite or share anything.
//!
//! The tool has one exit code for every failure, so what went wrong can only be told
//! from its texts. Those are all in `classify`. They were read in the source of version
//! 0.9.0 and may change with any other.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::time::timeout;

use crate::pages::one_line;
use crate::problem::{Problem, Proton};

const ROOT: &str = "/my-files";
const FOLDER: &str = "security_camera_footage";
/// Far more than the tool ever prints for one file.
const MAX_OUTPUT: u64 = 256 * 1024;
/// All that the tool gets to know of this program's environment. The token is not here.
const ENVIRONMENT: [&str; 10] = [
    "PATH",
    "HOME",
    "GNUPGHOME",
    "PASSWORD_STORE_DIR",
    "PROTON_DRIVE_CREDENTIALS_STORE",
    "PROTON_DRIVE_CACHE_DIR",
    "PROTON_DRIVE_LOG_LEVEL",
    // The only way out. See `proxy.rs`.
    "HTTPS_PROXY",
    // Windows programs cannot start without this one. Only tests run there.
    "SystemRoot",
    "TMPDIR",
];

/// Everything that can be asked of the tool. Do not add to this without need: the
/// session it uses covers the whole Proton account.
enum Command<'a> {
    /// Shows the account's own folder, to see whether the session works.
    Check,
    CreateFolder,
    Upload(&'a Path),
    /// Shows one file in the folder.
    Info(&'a str),
}

impl Command<'_> {
    fn arguments(&self) -> Vec<OsString> {
        let folder = format!("{ROOT}/{FOLDER}");
        let mut args: Vec<OsString> = vec!["filesystem".into()];
        match self {
            Command::Check => args.extend(["info".into(), "--json".into(), ROOT.into()]),
            Command::CreateFolder => args.extend([
                "create-folder".into(),
                "--json".into(),
                ROOT.into(),
                FOLDER.into(),
            ]),
            Command::Upload(file) => args.extend([
                "upload".into(),
                "--json".into(),
                "--skip-thumbnails".into(),
                "--file-conflict-strategy".into(),
                "skip".into(),
                file.into(),
                folder.into(),
            ]),
            Command::Info(name) => args.extend([
                "info".into(),
                "--json".into(),
                format!("{folder}/{name}").into(),
            ]),
        }
        args
    }
}

/// How long the tool may take.
#[derive(Clone, Copy)]
pub struct Limits {
    pub command: Duration,
    /// For an upload, on top of what its size needs.
    pub upload: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            command: Duration::from_secs(3 * 60),
            upload: Duration::from_secs(10 * 60),
        }
    }
}

/// The slowest connection worth waiting for, in bytes a second.
const SLOWEST: u64 = 64 * 1024;

pub struct Cli {
    pub program: PathBuf,
    /// Set for the tool besides `ENVIRONMENT`.
    pub environment: Vec<(String, OsString)>,
    pub limits: Limits,
}

/// Why the tool failed, and the text that says so.
#[derive(Debug)]
struct Failure {
    problem: Problem,
    text: String,
}

impl Failure {
    fn new(problem: Problem, text: impl Into<String>) -> Self {
        let text = text.into();
        Failure { problem, text }
    }

    fn not_found(&self) -> bool {
        self.text.contains("Node not found")
    }
}

/// What an upload prints.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    failed_items: u64,
    #[serde(default)]
    failures: Vec<FailedItem>,
}

#[derive(Deserialize)]
struct FailedItem {
    error: String,
}

/// The part of a file's description that is used.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Node {
    #[serde(rename = "type")]
    kind: String,
    active_revision: Option<Revision>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Revision {
    claimed_size: Option<u64>,
}

/// Tells failures apart by their text. Whatever is not recognised is tried again.
fn classify(text: &str) -> Problem {
    let text = text.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| text.contains(w));
    if has(&[
        "you need to login first",
        "failed to load session",
        "invalid refresh token",
    ]) {
        return Problem::SignedOut;
    }
    if has(&[
        "too many server requests",
        "ratelimited",
        "too many requests",
    ]) {
        return Problem::RateLimited;
    }
    // This text comes from Proton's servers, so it is not in the tool's source.
    let storage = has(&["storage", "quota", "disk space", "drive space"]);
    if storage
        && has(&[
            "exceed",
            "full",
            "enough",
            "insufficient",
            "run out",
            "reached",
        ])
    {
        return Problem::Full;
    }
    if has(&[
        "too many server errors",
        "connectionerror",
        "unable to connect",
        "offline",
        "timed out",
        "timeout",
        "network",
        "fetch failed",
        "socket",
        "econn",
        "enotfound",
        "eai_again",
        "bad gateway",
        "service unavailable",
    ]) {
        return Problem::Network;
    }
    Problem::Unknown
}

/// For the log: one line, without links, since one can be a way to sign in.
fn loggable(text: &str) -> String {
    let words = text.split_whitespace();
    let words = words.map(|w| if w.contains("://") { "[link]" } else { w });
    one_line(&words.collect::<Vec<_>>().join(" "))
}

/// Reads all of it, so that the tool never waits, but keeps only the beginning.
async fn read_some(mut from: impl AsyncRead + Unpin) -> String {
    let mut kept = Vec::new();
    let _ = (&mut from).take(MAX_OUTPUT).read_to_end(&mut kept).await;
    let _ = tokio::io::copy(&mut from, &mut tokio::io::sink()).await;
    String::from_utf8_lossy(&kept).into_owned()
}

impl Cli {
    /// Runs one command and returns what it printed. The tool is killed if this is
    /// dropped or takes too long.
    async fn run(&self, command: &Command<'_>, limit: Duration) -> Result<String, Failure> {
        let inherited = ENVIRONMENT
            .iter()
            .filter_map(|key| Some((*key, std::env::var_os(key)?)));
        let mut child = tokio::process::Command::new(&self.program)
            .args(command.arguments())
            .env_clear()
            .envs(inherited)
            .envs(self.environment.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| Failure::new(Problem::Unknown, format!("could not start it: {e}")))?;
        let pipes = child.stdout.take().zip(child.stderr.take());
        let (stdout, stderr) =
            pipes.ok_or_else(|| Failure::new(Problem::Unknown, "it has no output"))?;
        let all = async { tokio::join!(read_some(stdout), read_some(stderr), child.wait()) };
        let (stdout, stderr, status) = timeout(limit, all)
            .await
            .map_err(|_| Failure::new(Problem::Timeout, "it took too long"))?;
        let status = status.map_err(|e| Failure::new(Problem::Unknown, e.to_string()))?;
        if status.success() {
            return Ok(stdout);
        }
        // An upload explains itself in its summary; what is on stderr only counts.
        let why = serde_json::from_str::<Summary>(stdout.trim()).ok();
        let why = why.and_then(|s| Some(s.failures.into_iter().next()?.error));
        let text = why.unwrap_or(stderr);
        let problem = classify(&text);
        Err(Failure::new(problem, format!("{status}: {text}")))
    }

    /// Whether the session works.
    pub async fn check(&self) -> Proton {
        match self.run(&Command::Check, self.limits.command).await {
            Ok(_) => Proton::Connected,
            Err(f) if f.problem == Problem::SignedOut => Proton::SignedOut,
            Err(f) => {
                eprintln!("proton check: {:?}: {}", f.problem, loggable(&f.text));
                Proton::Trouble
            }
        }
    }

    /// Uploads a file and makes sure that Proton lists it, under its own name and with
    /// `size` bytes. The tool itself skips a file that is already there.
    pub async fn save(&self, file: &Path, size: u64) -> Result<(), Problem> {
        let name = file.file_name().and_then(|n| n.to_str());
        let name = name.ok_or(Problem::Processing)?;
        let log = |f: Failure| {
            eprintln!("{name}: {:?}: {}", f.problem, loggable(&f.text));
            f.problem
        };
        let limit = self.limits.upload + Duration::from_secs(size / SLOWEST);
        let mut sent = self.run(&Command::Upload(file), limit).await;
        if sent.as_ref().is_err_and(Failure::not_found) {
            // If this fails, so does the upload after it, which then says why.
            let made = self.run(&Command::CreateFolder, self.limits.command).await;
            if let Err(f) = made {
                log(f);
            }
            sent = self.run(&Command::Upload(file), limit).await;
        }
        let summary = sent.map_err(log)?;
        let summary = serde_json::from_str::<Summary>(summary.trim());
        if !summary.is_ok_and(|s| s.failed_items == 0) {
            return Err(log(Failure::new(Problem::Unknown, "unreadable summary")));
        }

        // "Skipped" also covers another file with this name, so only the listing counts.
        let info = self.run(&Command::Info(name), self.limits.command).await;
        let info = info.map_err(|f| match f.not_found() {
            true => log(Failure::new(Problem::Mismatch, "Proton does not list it")),
            false => log(f),
        })?;
        let listed = serde_json::from_str::<Node>(info.trim())
            .ok()
            .filter(|n| n.kind == "file")
            .and_then(|n| n.active_revision?.claimed_size);
        if listed != Some(size) {
            let what = format!("listed with {listed:?} bytes, not {size}");
            return Err(log(Failure::new(Problem::Mismatch, what)));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_are_told_apart_by_their_text() {
        for (text, want) in [
            ("You need to login first", Problem::SignedOut),
            (
                "Failed to load session from pass (ensure pass is installed and gpg-agent can decrypt): Error: x",
                Problem::SignedOut,
            ),
            (
                "RateLimitedError: Too many server requests, please try again later",
                Problem::RateLimited,
            ),
            ("ValidationError: Storage quota exceeded", Problem::Full),
            ("ValidationError: Not enough storage space", Problem::Full),
            (
                "ServerError: Too many server errors, please try again later",
                Problem::Network,
            ),
            ("Error: Unable to connect. Is the computer able to access the url?", Problem::Network),
            ("TypeError: undefined is not a function", Problem::Unknown),
            ("ValidationError: 1 item(s) failed to upload", Problem::Unknown),
            ("", Problem::Unknown),
        ] {
            assert_eq!(classify(text), want, "{text}");
        }
    }

    /// Nothing here may delete, move, overwrite or share.
    #[test]
    fn only_harmless_commands_exist() {
        let file = Path::new("/spool/1.mp4");
        let all = [
            Command::Check,
            Command::CreateFolder,
            Command::Upload(file),
            Command::Info("1.mp4"),
        ];
        let lines = all.map(|c| {
            let args = c.arguments();
            let args: Vec<_> = args.iter().map(|a| a.to_str().unwrap()).collect();
            args.join(" ")
        });
        assert_eq!(
            lines,
            [
                "filesystem info --json /my-files",
                "filesystem create-folder --json /my-files security_camera_footage",
                "filesystem upload --json --skip-thumbnails --file-conflict-strategy skip /spool/1.mp4 /my-files/security_camera_footage",
                "filesystem info --json /my-files/security_camera_footage/1.mp4",
            ]
        );
    }

    #[test]
    fn links_never_reach_the_log() {
        let text =
            "Sign in:\n https://account.proton.me/desktop/login?app=drive#payload=secret now";
        assert_eq!(loggable(text), "Sign in: [link] now");
    }
}
