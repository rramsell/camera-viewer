//! Writing private files safely.

use std::io::Write;

/// Replaces `path` so that a crash or power cut leaves either the old or the new
/// contents, never a partial file. Only this user can read it.
pub fn write_private(path: &str, contents: &str) -> std::io::Result<()> {
    let tmp = format!("{path}.tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(contents.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)?;
    #[cfg(unix)]
    if let Some(dir) = std::path::Path::new(path).parent() {
        std::fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}
