//! A folder in memory where one video is kept for as long as it is worked on.

use std::path::Path;
use std::time::Duration;

/// Empties the folder when dropped, however the work ends.
pub struct Spool<'a>(pub &'a Path);

impl<'a> Spool<'a> {
    pub fn new(dir: &'a Path) -> Self {
        empty(dir);
        Spool(dir)
    }
}

impl Drop for Spool<'_> {
    fn drop(&mut self) {
        if empty(self.0) {
            return;
        }
        // On Windows a program that is being killed can hold on to its file.
        let dir = self.0.to_path_buf();
        std::thread::spawn(move || {
            for _ in 0..50 {
                std::thread::sleep(Duration::from_millis(100));
                if empty(&dir) {
                    return;
                }
            }
            eprintln!("could not empty the spool");
        });
    }
}

/// Deletes the files in a folder. Returns whether none are left.
pub fn empty(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let gone = entries.flatten().map(|e| std::fs::remove_file(e.path()));
    gone.filter(Result::is_err).count() == 0
}
