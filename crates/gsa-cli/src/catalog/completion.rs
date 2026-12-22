//! Local-first catalog lookup and asynchronous refresh for shell completion.

use super::{cache_path, fetch_manifest, https, read_cache, read_regular, save, validate, Catalog};
use gsa_model::privilege::effective_uid;
use std::fs;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const RETRY_DELAY: Duration = Duration::from_secs(60);

fn completion_cache_path(url: &str) -> Option<PathBuf> {
    if effective_uid() == 0 || !https(url) {
        return None;
    }
    cache_path(url)
}

fn cached(path: &Path) -> Option<(Catalog, bool)> {
    let (bytes, fresh) = read_cache(path)?;
    Some((validate(&bytes).ok()?, fresh))
}

fn retry_delayed(path: &Path) -> bool {
    read_regular(path, 0)
        .and_then(|(_, metadata)| metadata.modified().ok())
        .is_some_and(|time| time.elapsed().is_ok_and(|age| age < RETRY_DELAY))
}

pub(crate) fn for_completion(url: &str) -> Option<Catalog> {
    let path = completion_cache_path(url)?;
    let catalog = cached(&path);
    if !matches!(catalog, Some((_, true))) && !retry_delayed(&path.with_extension("retry")) {
        if let Ok(exe) = std::env::current_exe() {
            let mut worker = Command::new(exe);
            worker
                .args(["--refresh-completion-catalog", url])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            // SAFETY: setsid is async-signal-safe. No terminal or shell
            // job-control signal should be able to interrupt the refresh.
            unsafe {
                worker.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let _ = worker.spawn();
        }
    }
    catalog.map(|(catalog, _)| catalog)
}

pub(crate) fn refresh_completion(url: &str) {
    let Some(path) = completion_cache_path(url) else {
        return;
    };
    let Some(parent) = path.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let Ok(lock) = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path.with_extension("completion-lock"))
    else {
        return;
    };
    if !lock.metadata().is_ok_and(|metadata| metadata.is_file()) || lock.try_lock().is_err() {
        return;
    }
    let retry = path.with_extension("retry");
    if retry_delayed(&retry) || matches!(cached(&path), Some((_, true))) {
        return;
    }
    if let Ok(bytes) = fetch_manifest(url, "1") {
        if validate(&bytes).is_ok() && save(&path, &bytes).is_ok() {
            return;
        }
    }
    let _ = save(&retry, b"");
}
