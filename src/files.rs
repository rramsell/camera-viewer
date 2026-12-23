//! Writing private files safely.

use std::io::Write;
use std::sync::{Arc, Condvar, Mutex};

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

/// Saves a file on its own thread, so request handlers never wait for
/// the disk. If several saves queue up, only the newest contents are written.
pub struct Writer {
    shared: Arc<(Mutex<WriterState>, Condvar)>,
}

#[derive(Default)]
struct WriterState {
    pending: Option<String>,
    busy: bool,
}

impl Writer {
    /// `what` is in the file, for the log.
    pub fn start(path: String, what: &'static str) -> Self {
        let shared = Arc::new((Mutex::new(WriterState::default()), Condvar::new()));
        let thread_shared = shared.clone();
        std::thread::Builder::new()
            .name("writer".into())
            .spawn(move || {
                let (lock, changed) = &*thread_shared;
                loop {
                    let json = {
                        let mut state = changed
                            .wait_while(lock.lock().unwrap(), |s| s.pending.is_none())
                            .unwrap();
                        state.busy = true;
                        state.pending.take().unwrap_or_default()
                    };
                    if let Err(e) = write_private(&path, &json) {
                        eprintln!("could not save {what} to {path}: {e}");
                    }
                    lock.lock().unwrap().busy = false;
                    changed.notify_all();
                }
            })
            .expect("can start a writer thread");
        Writer { shared }
    }

    pub fn submit(&self, json: String) {
        let (lock, changed) = &*self.shared;
        lock.lock().unwrap().pending = Some(json);
        changed.notify_all();
    }

    /// Waits until everything submitted so far is on disk.
    pub fn flush(&self) {
        let (lock, changed) = &*self.shared;
        drop(
            changed
                .wait_while(lock.lock().unwrap(), |s| s.pending.is_some() || s.busy)
                .unwrap(),
        );
    }
}
