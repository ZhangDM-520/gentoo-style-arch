//! Host-state hygiene (docs/plans/plan-gentoo-qol.md shortlist 7): per-package log
//! browse/tail with a documented retention policy, the stale run-artifact
//! name classes, and the log-ownership report — all under the state root
//! (contract §J.1: logs live with the rest of the engine's state, one root,
//! one override, one prune story).
//!
//! Log policy (normative): build logs are `<state>/logs/<pkg>.log`, one per
//! package per run (a build truncates its own log). Retention (`-Ml --keep
//! N`) keeps the N NEWEST files per package among the `<pkg>.log*` name set
//! (rotated siblings share the stem) and removes the rest, loudly. The
//! default when a verb prunes without an explicit N is [`LOG_KEEP_DEFAULT`].

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::{protect, Row};

/// Files kept per package when a retention prune gives no N.
pub const LOG_KEEP_DEFAULT: usize = 3;

/// Lines printed by `-Ml --tail`.
pub const TAIL_LINES: usize = 20;

/// One log file under `<state>/logs/`.
#[derive(Clone, Debug)]
pub struct LogEntry {
    /// The package stem: the file name before its `.log` suffix chain.
    pub pkg: String,
    pub path: PathBuf,
    pub size: u64,
    pub mtime: SystemTime,
}

/// Every log file in `<state>/logs/`, sorted by package then newest first.
/// Unreadable entries are skipped, never guessed at.
pub fn log_entries(state: &Path) -> Vec<LogEntry> {
    let logs = state.join("logs");
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(&logs) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(pkg) = log_pkg_stem(&name) else {
            continue;
        };
        out.push(LogEntry {
            pkg,
            path,
            size: meta.len(),
            mtime: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        });
    }
    out.sort_by(|a, b| a.pkg.cmp(&b.pkg).then(b.mtime.cmp(&a.mtime)));
    out
}

/// The package stem of a log file name: `alpha.log`, `alpha.log.1` →
/// `alpha`; anything not in the `<stem>.log…` family is not a log.
fn log_pkg_stem(name: &str) -> Option<String> {
    let stem = name.split(".log").next().unwrap_or("");
    if stem.is_empty() || !name.contains(".log") {
        return None;
    }
    Some(stem.to_string())
}

/// A validated log with byte ranges for the last [`TAIL_LINES`] lines.
/// Keep the descriptor open so a concurrent rotation or retention prune
/// cannot change which file is streamed.
#[derive(Debug)]
pub struct LogTail {
    file: File,
    lines: Vec<Range<u64>>,
}

#[derive(Debug)]
pub enum LogTailWriteError {
    Source(io::Error),
    Output(io::Error),
}

impl LogTail {
    pub fn open(path: &Path) -> Result<Self, String> {
        Self::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))
    }

    fn read(path: &Path) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let len = file.metadata()?.len();
        let mut chunk = [0; 64 * 1024];
        validate_log(&mut file, len, &mut chunk)?;

        let mut lines = Vec::new();
        let mut pos = len;
        let mut end = len;
        'scan: while pos > 0 {
            let size = pos.min(chunk.len() as u64) as usize;
            pos -= size as u64;
            file.seek(SeekFrom::Start(pos))?;
            file.read_exact(&mut chunk[..size])?;
            for (index, byte) in chunk[..size].iter().enumerate().rev() {
                if *byte == b'\n' {
                    let at = pos + index as u64;
                    // A terminal newline delimits the last real line.
                    if at + 1 != len {
                        lines.push(at + 1..end);
                        if lines.len() == TAIL_LINES {
                            break 'scan;
                        }
                    }
                    end = at;
                }
            }
        }
        if len > 0 && lines.len() < TAIL_LINES {
            lines.push(0..end);
        }

        // Match the CRLF normalization of the original lines().join()
        // and the renderer's second lines() call. A final empty line in
        // the joined string is a terminator, not a rendered row.
        for (index, line) in lines.iter_mut().enumerate() {
            if line.end == len || line.is_empty() {
                continue;
            }
            let check = (line.end - line.start).min(if index == 0 { 1 } else { 2 });
            file.seek(SeekFrom::Start(line.end - check))?;
            file.read_exact(&mut chunk[..check as usize])?;
            line.end -= chunk[..check as usize]
                .iter()
                .rev()
                .take_while(|byte| **byte == b'\r')
                .count() as u64;
        }
        if lines.first().is_some_and(Range::is_empty) {
            lines.remove(0);
        }
        Ok(Self { file, lines })
    }

    /// Stream each line even when an individual log line is very large.
    /// The renderer needs only a short suffix to style the reason.
    pub fn write_rows(
        &mut self,
        out: &mut dyn Write,
        prefix: impl Fn(&str) -> String,
    ) -> Result<(), LogTailWriteError> {
        use LogTailWriteError::{Output, Source};

        if self.lines.is_empty() {
            return writeln!(out, "{} (empty log)", prefix("(empty log)")).map_err(Output);
        }
        let mut sample = [0; 16];
        let mut chunk = [0; 64 * 1024];
        for line in self.lines.iter().rev() {
            let len = line.end - line.start;
            let size = len.min(sample.len() as u64) as usize;
            self.file
                .seek(SeekFrom::Start(line.end - size as u64))
                .map_err(Source)?;
            self.file.read_exact(&mut sample[..size]).map_err(Source)?;
            self.file
                .seek(SeekFrom::Start(line.start))
                .map_err(Source)?;

            let suffix = String::from_utf8_lossy(&sample[..size]);
            write!(out, "{}", prefix(&suffix)).map_err(Output)?;
            if len > 0 {
                write!(out, " ").map_err(Output)?;
                let mut remaining = len;
                while remaining > 0 {
                    let size = remaining.min(chunk.len() as u64) as usize;
                    if let Err(error) = self.file.read_exact(&mut chunk[..size]) {
                        // Keep the failure row separate from the unfinished tail row.
                        let _ = writeln!(out);
                        return Err(Source(error));
                    }
                    out.write_all(&chunk[..size]).map_err(Output)?;
                    remaining -= size as u64;
                }
            }
            writeln!(out).map_err(Output)?;
        }
        Ok(())
    }
}

fn validate_log(file: &mut File, len: u64, chunk: &mut [u8]) -> io::Result<()> {
    let mut remaining = len;
    let mut split = 0;
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "stream did not contain valid UTF-8",
        )
    };
    while remaining > 0 {
        let count = remaining.min((chunk.len() - split) as u64) as usize;
        let end = split + count;
        file.read_exact(&mut chunk[split..end])?;
        remaining -= count as u64;
        split = match std::str::from_utf8(&chunk[..end]) {
            Ok(_) => 0,
            Err(error) if error.error_len().is_none() && remaining > 0 => {
                chunk.copy_within(error.valid_up_to()..end, 0);
                end - error.valid_up_to()
            }
            Err(_) => return Err(invalid()),
        };
    }
    Ok(())
}

/// Log retention (§B.7 `-Ml --keep N`): keep the N newest files per
/// package, remove the rest. A package with ≤N files is untouched (its rows
/// say `kept`); nothing outside `<state>/logs/` is ever considered. Rows:
/// `<path> <prune|pruned|kept> log-retention keep=<N>` — present-tense
/// actions are the dry-run plan, past-tense the applied mutation (the
/// [`crate`] row convention).
pub fn prune_logs(state: &Path, keep: usize, apply: bool) -> Vec<Row> {
    let mut rows = Vec::new();
    let entries = log_entries(state);
    let mut by_pkg: Vec<(String, Vec<LogEntry>)> = Vec::new();
    for entry in entries {
        match by_pkg.iter_mut().find(|(pkg, _)| *pkg == entry.pkg) {
            Some((_, list)) => list.push(entry),
            None => by_pkg.push((entry.pkg.clone(), vec![entry])),
        }
    }
    for (_, list) in by_pkg {
        for (idx, entry) in list.iter().enumerate() {
            if idx < keep {
                rows.push(protect::keep_row(
                    &entry.path.display().to_string(),
                    &format!("log-retention keep={keep}"),
                ));
                continue;
            }
            if !apply {
                rows.push(Row::new(
                    entry.path.display().to_string(),
                    "prune",
                    format!("log-retention keep={keep}"),
                ));
                continue;
            }
            match std::fs::remove_file(&entry.path) {
                Ok(()) => rows.push(Row::new(
                    entry.path.display().to_string(),
                    "pruned",
                    format!("log-retention keep={keep}"),
                )),
                Err(error) => rows.push(Row::new(
                    entry.path.display().to_string(),
                    "failed",
                    format!("log-retention cannot remove: {error}"),
                )),
            }
        }
    }
    rows.sort_by(|a, b| a.subject.cmp(&b.subject));
    rows
}

/// The stale run-artifact name classes (contract §K.3's orphan sweep and
/// the fish audit's "Stale runtime/error artifacts" — the scopes must never
/// drift): `.lane*.result`, `*.tmp.*`, `*.srcinfo.err` recursively under the
/// state root; `.srcinfo.err`, `*.gsa-vcs-revisions.tmp.*` in the packages
/// tree outside `src/`/`pkg/`/`build/`. Returns `(path, class)`.
pub fn stale_artifacts(state: &Path, repo_root: Option<&Path>) -> Vec<(PathBuf, &'static str)> {
    let mut out = Vec::new();
    let mut stack = vec![state.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                stack.push(path);
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(class) = stale_class(&name) {
                out.push((path, class));
            }
        }
    }
    let mut stack: Vec<_> = repo_root
        .map(|root| root.join("packages"))
        .into_iter()
        .collect();
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            if meta.is_dir() {
                // makepkg's own trees are prune-strength territory, never
                // the stale-artifact sweep's.
                if name != "src" && name != "pkg" && name != "build" {
                    stack.push(path);
                }
                continue;
            }
            if name == ".srcinfo.err" {
                out.push((path, "srcinfo-err"));
            } else if name.ends_with(".gsa-vcs-revisions.tmp.")
                || name.contains(".gsa-vcs-revisions.tmp.")
            {
                out.push((path, "vcs-revisions-tmp"));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn stale_class(name: &str) -> Option<&'static str> {
    if name.ends_with(".tmp.") || name.contains(".tmp.") {
        // `*.tmp.*` (a temp name mid-publication) — but not the quarantine
        // form `<path>.stale.<epoch>.<pid>`, which §J.5 preserves.
        if name.contains(".stale.") {
            return None;
        }
        return Some("tmp-artifact");
    }
    if name.starts_with(".lane") && name.ends_with(".result") {
        return Some("lane-result");
    }
    if name.ends_with(".srcinfo.err") {
        return Some("srcinfo-err");
    }
    None
}

/// Ownership report (rule 19 / §J.5): state-root files not owned by the
/// build user. Report-only even under `--fix` — the root supervisor's
/// startup repair owns the remedy, and an unprivileged run's quarantine is
/// a write-time gate, not a doctor repair.
pub fn ownership_rows(state: &Path) -> Vec<Row> {
    let mut rows = Vec::new();
    // The expected owner is the STATE ROOT's own owner, never the invoking
    // user: the root is root-owned by design (§J, rule 19), so comparing
    // against the caller turned every correct file into a finding for an
    // unprivileged `-Md` (2026-11-11). An absent root has no expectation.
    use std::os::unix::fs::MetadataExt;
    let uid = match std::fs::metadata(state) {
        Ok(meta) => meta.uid(),
        Err(_) => return rows,
    };
    let mut stack = vec![state.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.uid() != uid {
                rows.push(Row::new(
                    path.display().to_string(),
                    "wrong-owner",
                    format!(
                        "uid={} want={uid} — root repairs owners at startup (§J.5)",
                        meta.uid()
                    ),
                ));
            }
            if meta.is_dir() {
                stack.push(path);
            }
        }
    }
    rows.sort_by(|a, b| a.subject.cmp(&b.subject));
    rows
}

/// The stale-artifact repair: state-root artifacts are removed (they are
/// the engine's own dead temporaries, §K.3's sweep class); packages-tree
/// artifacts are REPORTED and left alone — a maintain repair never writes
/// outside the state root. Rows:
/// `<path> <prune|pruned|kept> stale-artifact <class>`.
pub fn prune_stale_artifacts(state: &Path, repo_root: Option<&Path>, apply: bool) -> Vec<Row> {
    let mut rows = Vec::new();
    for (path, class) in stale_artifacts(state, repo_root) {
        let in_state = path.starts_with(state);
        if !in_state {
            rows.push(protect::keep_row(
                &path.display().to_string(),
                &format!("stale-artifact {class} outside-state-root"),
            ));
            continue;
        }
        if !apply {
            rows.push(Row::new(
                path.display().to_string(),
                "prune",
                format!("stale-artifact {class}"),
            ));
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => rows.push(Row::new(
                path.display().to_string(),
                "pruned",
                format!("stale-artifact {class}"),
            )),
            Err(error) => rows.push(Row::new(
                path.display().to_string(),
                "failed",
                format!("stale-artifact cannot remove: {error}"),
            )),
        }
    }
    rows
}
