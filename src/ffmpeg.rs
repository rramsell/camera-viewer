//! The one place that starts ffmpeg. It reads whatever the DVR sends, so it is told
//! nothing that it does not need.

use tokio::process::Command;

/// All that ffmpeg gets of this program's environment. The passwords and the uploader's
/// token are not here.
const ENVIRONMENT: [&str; 2] = [
    "PATH",
    // Windows programs cannot start without this one. Only tests run there.
    "SystemRoot",
];

/// An ffmpeg that is killed when it is dropped.
pub fn ffmpeg() -> Command {
    let mut command = Command::new("ffmpeg");
    let inherited = ENVIRONMENT
        .iter()
        .filter_map(|key| Some((*key, std::env::var_os(key)?)));
    command.env_clear().envs(inherited).kill_on_drop(true);
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    #[tokio::test]
    async fn it_starts_and_is_told_no_secrets() {
        let mut command = ffmpeg();
        let given = command.as_std().get_envs();
        for (key, _) in given {
            assert!(ENVIRONMENT.iter().any(|k| key == *k), "{key:?}");
        }
        // Without `env_clear`, the rest would be passed on without being listed above.
        assert!(format!("{:?}", command.as_std()).starts_with("env -i ") || cfg!(windows));
        let output = command.arg("-version").output().await.unwrap();
        assert!(output.status.success());
    }

    fn sources(dir: &Path) -> Vec<PathBuf> {
        let entries = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path());
        let (dirs, files): (Vec<_>, Vec<_>) = entries.partition(|p| p.is_dir());
        let below = dirs.iter().flat_map(|d| sources(d));
        files.into_iter().chain(below).collect()
    }

    #[test]
    fn nothing_else_starts_it() {
        let all = sources(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/src")));
        let mut starting = Vec::new();
        for file in all {
            if std::fs::read_to_string(&file)
                .unwrap()
                .contains("Command::new(\"ffmpeg\")")
            {
                starting.push(file.file_name().unwrap().to_str().unwrap().to_string());
            }
        }
        starting.sort();
        // `tests.rs` makes a video to test with.
        assert_eq!(starting, ["ffmpeg.rs", "tests.rs"]);
    }
}
