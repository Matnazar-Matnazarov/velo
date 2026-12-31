//! Small text files the player keeps. Every window is a process of its own, so
//! a file is read again right before it is written: what another window has
//! put there in the meantime stays.

use std::fs::{File, TryLockError};
use std::io::{Error, ErrorKind, Result};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// Replaces the text of `file` by what `change` makes of it. Whoever reads the
/// file sees the old or the new text, never half of one.
pub fn update(file: &Path, change: impl FnOnce(&str) -> String) -> Result<()> {
    let dir = file.parent().ok_or(ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(dir)?;
    let _alone = lock(&dir.join(".lock"));
    let old = match std::fs::read(file) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        // Better not saved than everything lost.
        Err(e) => return Err(e),
    };
    let new = change(&old);
    if new == old {
        return Ok(());
    }
    let name = file.file_name().ok_or(ErrorKind::InvalidInput)?.to_string_lossy();
    // Should the lock not be there, two writers still do not share this one.
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let tmp = dir.join(format!(".{name}.{}.{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed)));
    std::fs::write(&tmp, new).and_then(|()| std::fs::rename(&tmp, file)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Keeps other windows from writing until dropped. They take a moment; if it
/// lasts longer something is wrong, and the user does not wait for that.
fn lock(path: &Path) -> Result<File> {
    const PATIENCE: Duration = Duration::from_millis(500);
    let file = File::options().write(true).create(true).truncate(false).open(path)?;
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if start.elapsed() < PATIENCE => std::thread::sleep(Duration::from_millis(1)),
            Err(TryLockError::WouldBlock) => return Err(Error::from(ErrorKind::TimedOut)),
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_lost_when_all_write_at_once() {
        let dir = std::env::temp_dir().join(format!("velo-store-{}", std::process::id()));
        let file = dir.join("deep").join("list");
        std::thread::scope(|s| {
            for i in 0..4 {
                let file = &file;
                s.spawn(move || {
                    for j in 0..10 {
                        update(file, |old| format!("{old}{i}-{j}\n")).unwrap();
                    }
                });
            }
        });
        let text = std::fs::read_to_string(&file).unwrap();
        let left: Vec<_> = std::fs::read_dir(file.parent().unwrap()).unwrap().flatten().map(|e| e.file_name()).collect();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(text.lines().count(), 40);
        assert_eq!(left.len(), 2, "only the file and the lock: {left:?}");
    }
}
