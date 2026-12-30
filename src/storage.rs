use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::Path,
};

pub(crate) struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        // A subprocess can briefly inherit the open file while it starts.
        let _ = self.0.unlock();
    }
}

pub(crate) fn lock(path: &Path, nonblocking: bool) -> io::Result<Lock> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(parent)?;
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    if nonblocking {
        lock.try_lock().map_err(|error| match error {
            fs::TryLockError::WouldBlock => io::Error::new(
                io::ErrorKind::WouldBlock,
                "Another save is in progress. Try again.",
            ),
            fs::TryLockError::Error(error) => error,
        })?;
    } else {
        lock.lock()?;
    }
    Ok(Lock(lock))
}

pub(crate) fn write_atomic(
    path: &Path,
    contents: &[u8],
    replace: bool,
    validate: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let temporary = path.with_added_extension(format!("{}.tmp", std::process::id()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary)?;
    let result = (|| {
        file.write_all(contents)?;
        file.sync_all()?;
        drop(file);
        validate()?;
        if replace {
            fs::rename(&temporary, path)
        } else {
            // Publish the synced create_new file without replacing the destination.
            fs::hard_link(&temporary, path)
        }
    })();
    if result.is_err() || !replace {
        let _ = fs::remove_file(&temporary);
    }
    result
}
