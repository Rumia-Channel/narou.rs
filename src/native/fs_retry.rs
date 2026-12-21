//! Bounded retries for transient filesystem lock denials and replace errors.
//!
//! Windows filesystems (exFAT in particular) can report a contended
//! `LockFileEx` or a replace of a briefly held file as `ERROR_ACCESS_DENIED`
//! or `ERROR_SHARING_VIOLATION` instead of the usual lock-contended code.
//! Retrying only those transient denials keeps the existing fail-fast
//! semantics for a live holder while letting a momentary race resolve.

use std::fs;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use fs2::FileExt;
use tempfile::NamedTempFile;

pub(crate) const OS_LOCK_RETRY_TIMEOUT: Duration = Duration::from_secs(30);
const RENAME_RETRIES: u32 = 20;

fn retry_delay(attempt: &mut u32, max_ms: u64) -> Duration {
    *attempt = attempt.saturating_add(1);
    Duration::from_millis((u64::from(*attempt) * 5).min(max_ms))
}

/// The standard signal that another holder currently owns the lock. These
/// keep the caller's fail-fast behavior (for example an in-process nested
/// exclusive lock must still be rejected immediately).
pub(crate) fn is_known_lock_contention(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::WouldBlock
        || error.raw_os_error() == fs2::lock_contended_error().raw_os_error()
}

/// A lock conflict reported as a transient permission/sharing denial by
/// Windows filesystems. Only these retry without changing known-contention
/// semantics.
pub(crate) fn is_retryable_lock_denial(error: &io::Error) -> bool {
    #[cfg(windows)]
    {
        matches!(error.raw_os_error(), Some(5 | 32 | 205))
    }
    #[cfg(not(windows))]
    {
        let _ = error;
        false
    }
}

pub(crate) fn is_lock_contention(error: &io::Error) -> bool {
    is_known_lock_contention(error) || is_retryable_lock_denial(error)
}

fn is_transient_file_denial(error: &io::Error) -> bool {
    #[cfg(windows)]
    {
        matches!(error.raw_os_error(), Some(5 | 32 | 33))
    }
    #[cfg(not(windows))]
    {
        let _ = error;
        false
    }
}

/// Retry a non-blocking lock attempt while the OS reports a transient denial.
pub(crate) fn retry_lock_denial<T>(
    mut attempt: impl FnMut() -> io::Result<T>,
    timeout: Duration,
) -> io::Result<T> {
    let started = Instant::now();
    let mut attempt_no = 0;
    loop {
        match attempt() {
            Ok(value) => return Ok(value),
            Err(error) if is_retryable_lock_denial(&error) && started.elapsed() < timeout => {
                std::thread::sleep(retry_delay(&mut attempt_no, 50));
            }
            Err(error) => return Err(error),
        }
    }
}

/// Acquire a blocking-style lock with bounded retries. Used where the code
/// previously called `lock_exclusive`/`lock_shared`, which waits for a live
/// holder but can surface a transient OS denial on exFAT.
pub(crate) fn lock_with_retry(file: &fs::File, exclusive: bool, timeout: Duration) -> io::Result<()> {
    let started = Instant::now();
    let mut attempt_no = 0;
    loop {
        let result = if exclusive {
            FileExt::try_lock_exclusive(file)
        } else {
            FileExt::try_lock_shared(file)
        };
        match result {
            Ok(()) => return Ok(()),
            Err(error) if is_lock_contention(&error) && started.elapsed() < timeout => {
                std::thread::sleep(retry_delay(&mut attempt_no, 50));
            }
            Err(error) => return Err(error),
        }
    }
}

/// Persist a named temporary file over `path`, retrying transient Windows
/// replace denials without weakening atomicity (the source remains the same
/// fully-written temporary file).
pub(crate) fn persist_named_with_retry(mut temporary: NamedTempFile, path: &Path) -> io::Result<()> {
    let mut attempt_no = 0;
    loop {
        match temporary.persist(path) {
            Ok(_) => return Ok(()),
            Err(error) if is_transient_file_denial(&error.error) && attempt_no < RENAME_RETRIES => {
                temporary = error.file;
                std::thread::sleep(retry_delay(&mut attempt_no, 100));
            }
            Err(error) => return Err(error.error),
        }
    }
}

/// Rename `from` over `to` (Windows replace-existing semantics) with bounded
/// retries for transient access/sharing denials.
pub(crate) fn rename_replace_with_retry(from: &Path, to: &Path) -> io::Result<()> {
    let mut attempt_no = 0;
    loop {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error) if is_transient_file_denial(&error) && attempt_no < RENAME_RETRIES => {
                std::thread::sleep(retry_delay(&mut attempt_no, 100));
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn lock_with_retry_waits_for_a_transient_holder() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("contended.lock");
        let holder = fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(&path).unwrap();
        FileExt::lock_exclusive(&holder).unwrap();
        let (acquired_tx, acquired_rx) = mpsc::channel();
        let release = std::thread::spawn(move || {
            acquired_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            drop(holder);
        });
        let waiter_path = path.clone();
        let waiter = std::thread::spawn(move || {
            let file = fs::OpenOptions::new().read(true).write(true).open(&waiter_path).unwrap();
            let started = Instant::now();
            lock_with_retry(&file, true, Duration::from_secs(5)).unwrap();
            FileExt::unlock(&file).unwrap();
            started.elapsed()
        });
        std::thread::sleep(Duration::from_millis(150));
        acquired_tx.send(()).unwrap();
        release.join().unwrap();
        let waited = waiter.join().unwrap();
        assert!(waited >= Duration::from_millis(100), "waiter must not bypass a held lock: {waited:?}");
    }

    #[test]
    fn lock_with_retry_times_out_when_the_holder_never_releases() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("held.lock");
        let holder = fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(&path).unwrap();
        FileExt::lock_exclusive(&holder).unwrap();
        let file = fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        let started = Instant::now();
        let error = lock_with_retry(&file, true, Duration::from_millis(80)).unwrap_err();
        assert!(is_lock_contention(&error), "unexpected error: {error}");
        assert!(started.elapsed() >= Duration::from_millis(70));
    }

    #[test]
    fn retry_lock_denial_only_retries_transient_denial_codes() {
        let mut attempts = 0;
        let error = retry_lock_denial(
            || {
                attempts += 1;
                Err::<(), _>(io::Error::new(io::ErrorKind::PermissionDenied, "permanent"))
            },
            Duration::from_secs(1),
        )
        .unwrap_err();
        assert_eq!(attempts, 1, "a plain permission error is not retried: {error}");
        #[cfg(windows)]
        {
            let mut attempts = 0;
            retry_lock_denial(
                || {
                    attempts += 1;
                    if attempts < 3 {
                        Err(io::Error::from_raw_os_error(5))
                    } else {
                        Ok(())
                    }
                },
                Duration::from_secs(1),
            )
            .unwrap();
            assert_eq!(attempts, 3);
        }
    }
}
