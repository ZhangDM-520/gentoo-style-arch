//! Pinned packaging Git checkouts. All cache access runs as the build user.

use std::fs;
use std::io::{IsTerminal, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use gsa_model::bounded::{self, BoundedError};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Source {
    Official,
    Aur,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Self::Official => "official",
            Self::Aur => "aur",
        }
    }

    fn url(self, base: &str) -> String {
        match self {
            Self::Official => {
                format!("https://gitlab.archlinux.org/archlinux/packaging/packages/{base}.git")
            }
            Self::Aur => format!("https://aur.archlinux.org/{base}.git"),
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Checkout {
    pub source: Source,
    pub base: String,
    pub commit: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Resolved {
    pub checkout: Checkout,
    pub srcinfo: String,
    pub approved: bool,
}

pub(crate) fn valid_commit(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn repo_path(cache: &Path, source: Source, base: &str) -> Result<PathBuf, String> {
    if !crate::catalog::valid_id(base) || base.starts_with(['-', '.']) {
        return Err(format!("invalid package base {base:?}"));
    }
    Ok(cache.join(source.name()).join(format!("{base}.git")))
}

fn git(repo: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_COUNT", "0")
        .arg("--git-dir")
        .arg(repo);
    command
}

pub(super) fn checked(command: &mut Command) -> Result<Output, String> {
    let output = command.output().map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(output)
    } else {
        let detail = String::from_utf8_lossy(&output.stderr);
        if detail.trim().is_empty() {
            Err(format!(
                "{} exited {}",
                command.get_program().to_string_lossy(),
                output.status
            ))
        } else {
            Err(detail.trim().to_owned())
        }
    }
}

pub(crate) fn resolve_for_build(
    source: Source,
    base: &str,
    version: Option<&str>,
) -> Result<Resolved, String> {
    let binary = std::env::current_exe().map_err(|error| error.to_string())?;
    let mut command = gsa_model::privilege::build_command(binary);
    command.args(["--read-external-recipe", source.name(), base]);
    if let Some(version) = version {
        command.arg(version);
    }
    let output = checked(&mut command)?;
    serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())
}

fn lock_until(file: &fs::File, deadline: Instant) -> std::io::Result<()> {
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        if !matches!(
            error.kind(),
            std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
        ) {
            return Err(error);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "another checkout still holds the cache lock; retry after it finishes",
            ));
        }
        std::thread::sleep(remaining.min(Duration::from_millis(100)));
    }
}

pub(crate) fn read(args: &[String], out: &mut dyn std::io::Write) -> Result<(), String> {
    crate::catalog::require_unprivileged()?;
    let (source, base, reference) = match args {
        [source, base, version] if source == "official" => {
            if version.is_empty()
                || !version
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._+:-~".contains(&byte))
            {
                return Err(format!("invalid official release version {version:?}"));
            }
            (
                Source::Official,
                base,
                format!("refs/tags/{}", version.replace(':', "-")),
            )
        }
        [source, base] if source == "aur" => (Source::Aur, base, "HEAD".to_string()),
        _ => return Err("expected official BASE VERSION or aur BASE".into()),
    };
    let cache = crate::catalog::cache_base()
        .ok_or("cannot resolve recipe cache directory")?
        .join("recipes");
    let repo = repo_path(&cache, source, base)?;
    fs::create_dir_all(repo.parent().expect("recipe cache parent"))
        .map_err(|error| error.to_string())?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(repo.with_extension("lock"))
        .map_err(|error| error.to_string())?;
    if !lock
        .metadata()
        .map_err(|error| error.to_string())?
        .is_file()
    {
        return Err("recipe cache lock is not a regular file".into());
    }
    let subject = format!("{} {base}", source.name());
    lock_until(&lock, Instant::now() + Duration::from_secs(30))
        .map_err(|error| format!("{subject}: waiting for the recipe cache lock: {error}"))?;

    if !repo.join("HEAD").is_file() {
        checked(git(&repo).args(["init", "--bare", "--quiet"]))?;
        // Keep commit objects used by concurrent runs even after a ref moves.
        checked(git(&repo).args(["config", "gc.auto", "0"]))?;
    }
    let pinned_ref = if matches!(source, Source::Official) {
        reference.as_str()
    } else {
        "refs/gsa/latest"
    };
    let revision = format!("{pinned_ref}^{{commit}}");
    if !matches!(source, Source::Official) || resolve_commit(&repo, &revision).is_err() {
        let mut command = git(&repo);
        command.args([
            "fetch",
            "--quiet",
            "--no-tags",
            "--",
            &source.url(base),
            &format!("+{reference}:{pinned_ref}"),
        ]);
        match bounded::output(&mut command, Duration::from_secs(120)) {
            Ok(result) if result.status.success() => {}
            Ok(result) => return Err(format!(
                "{subject}: Git fetch for {reference} returned {}; check the packaging ref and network access",
                result.status
            )),
            Err(BoundedError::Timeout) => return Err(format!(
                "{subject}: Git fetch for {reference} timed out after 120 seconds; retry when the remote is reachable"
            )),
            Err(BoundedError::Io(error)) => return Err(format!(
                "{subject}: could not run Git fetch for {reference}: {error}"
            )),
        }
    }
    let commit = resolve_commit(&repo, &revision)?;
    let srcinfo = read_metadata(
        git(&repo).args(["show", &format!("{commit}:.SRCINFO")]),
        base,
    )?;
    serde_json::to_writer(
        out,
        &Resolved {
            checkout: Checkout {
                source,
                base: base.clone(),
                commit: commit.clone(),
            },
            srcinfo,
            approved: matches!(source, Source::Aur) && approved(base, &commit)?,
        },
    )
    .map_err(|error| error.to_string())
}

fn resolve_commit(repo: &Path, revision: &str) -> Result<String, String> {
    let output = checked(git(repo).args(["rev-parse", "--verify", revision]))?;
    let commit = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    valid_commit(&commit)
        .then_some(commit)
        .ok_or_else(|| "invalid recipe Git commit".into())
}

impl Checkout {
    pub fn archive(&self, cache: &Path) -> Result<Vec<u8>, String> {
        if !valid_commit(&self.commit) {
            return Err("invalid recipe Git commit".into());
        }
        let repo = repo_path(cache, self.source, &self.base)?;
        bounded_git(
            git(&repo).args([
                "archive",
                "--format=tar",
                &format!("{}^{{tree}}", self.commit),
            ]),
            256 * 1024 * 1024,
            "pinned Git archive",
        )
    }
}

fn approval_path(base: &str, commit: &str) -> Result<PathBuf, String> {
    if !crate::catalog::valid_id(base) || !valid_commit(commit) {
        return Err("invalid AUR approval identity".into());
    }
    let home = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            gsa_model::config::build_user_home()
                .ok()
                .map(|home| home.join(".local/state"))
        })
        .ok_or("cannot resolve build user's state directory")?;
    Ok(home.join("gsa/aur-approvals").join(base).join(commit))
}

fn approved(base: &str, commit: &str) -> Result<bool, String> {
    let path = approval_path(base, commit)?;
    Ok(
        crate::catalog::read_regular(&path, 40)
            .is_some_and(|(bytes, _)| bytes == commit.as_bytes()),
    )
}

pub(crate) fn approve(args: &[String]) -> Result<(), String> {
    crate::catalog::require_unprivileged()?;
    let [base, commit] = args else {
        return Err("expected an AUR package base and commit".into());
    };
    let path = approval_path(base, commit)?;
    crate::catalog::save(&path, commit.as_bytes()).map_err(|error| error.to_string())?;
    crate::catalog::save(&path.with_file_name("latest"), commit.as_bytes())
        .map_err(|error| error.to_string())
}

pub(crate) fn review_diff(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    crate::catalog::require_unprivileged()?;
    let (base, commit, mode) = match args {
        [base, commit] => (base, commit, None),
        [base, commit, mode] if mode == "--review" => (base, commit, Some(false)),
        [base, commit, mode] if mode == "--review-color" => (base, commit, Some(true)),
        _ => return Err("expected an AUR package base and commit".into()),
    };
    let path = approval_path(base, commit)?;
    let previous = crate::catalog::read_regular(&path.with_file_name("latest"), 40)
        .and_then(|(bytes, _)| String::from_utf8(bytes).ok())
        .filter(|value| valid_commit(value));
    let cache = crate::catalog::cache_base()
        .ok_or("cannot resolve recipe cache")?
        .join("recipes");
    let repo = repo_path(&cache, Source::Aur, base)?;
    let previous = previous.filter(|value| {
        checked(git(&repo).args(["cat-file", "-e", &format!("{value}^{{commit}}")])).is_ok()
    });
    let empty_tree = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
    let mut diff = git(&repo);
    diff.args([
        "-c",
        "core.quotePath=true",
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--binary",
        previous.as_deref().unwrap_or(empty_tree),
        commit,
        "--",
    ]);
    let first = mode.is_some() && previous.is_none();
    if first {
        diff.arg(":(exclude)PKGBUILD");
    }
    let patch = escaped(&checked(&mut diff)?.stdout);
    let Some(color) = mode else {
        return out.write_all(patch.as_bytes()).map_err(|e| e.to_string());
    };
    let mut page = format!("\n━━ AUR recipe review ━━\n{base} at {commit}\n");
    if first {
        let source = checked(git(&repo).args(["cat-file", "blob", &format!("{commit}:PKGBUILD")]))?;
        page.push_str("\n── PKGBUILD ──\n");
        page.push_str(&highlight(escaped(&source.stdout), "bash", color));
    }
    if !patch.is_empty() {
        page.push_str(if first {
            "\n── Other files ──\n"
        } else {
            "\n── Revision diff ──\n"
        });
        page.push_str(&highlight(patch, "diff", color));
    }
    page.push_str("\n━━ End of AUR review ━━\n\n");
    crate::pager::display(
        &page,
        out,
        std::io::stdout().is_terminal(),
        Stdio::inherit(),
    )
    .map_err(|e| e.to_string())
}

// Only sanitized input reaches bat. Drain stdout while feeding stdin so a
// large recipe cannot fill both pipes and stall the approval prompt.
fn highlight(text: String, language: &str, color: bool) -> String {
    if !color {
        return text;
    }
    let Ok(mut child) = Command::new("bat")
        .args([
            "--no-config",
            "--paging=never",
            "--style=plain",
            "--wrap=never",
            "--color=always",
            "--language",
            language,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return text;
    };
    let mut input = child.stdin.take().expect("piped bat input");
    let highlighted = std::thread::scope(|scope| {
        let bytes = text.as_bytes();
        let writer = scope.spawn(move || input.write_all(bytes));
        let result = child.wait_with_output().ok()?;
        writer.join().ok()?.ok()?;
        if !result.status.success() || result.stdout.is_empty() {
            return None;
        }
        String::from_utf8(result.stdout).ok()
    });
    highlighted.unwrap_or(text)
}

fn escaped(bytes: &[u8]) -> String {
    let mut text = String::new();
    for ch in String::from_utf8_lossy(bytes).chars() {
        if ch.is_control() && ch != '\n' && ch != '\t' {
            text.extend(ch.escape_default());
        } else {
            text.push(ch);
        }
    }
    text
}

#[test]
fn review_preserves_layout_and_escapes_terminal_commands() {
    assert_eq!(
        escaped(b"\tcmd\n\x1b[2J\r\x07"),
        "\tcmd\n\\u{1b}[2J\\r\\u{7}"
    );
}

fn bounded_git(command: &mut Command, limit: u64, label: &str) -> Result<Vec<u8>, String> {
    let mut child = command
        .stdout(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let bytes = crate::catalog::bounded(child.stdout.take().expect("piped Git output"), limit);
    let status = child.wait().map_err(|e| e.to_string())?;
    let bytes = bytes.ok_or_else(|| format!("cannot read {label} within size limit"))?;
    if !status.success() {
        return Err(format!("cannot read {label}: Git exited {status}"));
    }
    Ok(bytes)
}

fn read_metadata(command: &mut Command, base: &str) -> Result<String, String> {
    let bytes = bounded_git(command, 1024 * 1024, &format!("{base}: .SRCINFO"))?;
    String::from_utf8(bytes).map_err(|error| error.to_string())
}

#[test]
fn oversized_metadata_closes_the_pipe_before_the_producer_finishes() {
    let marker = std::env::temp_dir().join(format!("gsa-metadata-{}", std::process::id()));
    let mut producer = Command::new("sh");
    producer
        .args([
            "-c",
            r#"head -c 16777216 /dev/zero && touch "$1""#,
            "producer",
        ])
        .arg(&marker);
    assert!(read_metadata(&mut producer, "fixture")
        .unwrap_err()
        .contains("size limit"));
    let finished = marker.exists();
    if finished {
        fs::remove_file(marker).unwrap();
    }
    assert!(!finished, "oversized metadata was read in full");
}

#[test]
fn external_cache_lock_times_out_then_recovers() {
    let path = std::env::temp_dir().join(format!("gsa-test-checkout-lock-{}", std::process::id()));
    let holder = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    let waiter = fs::File::open(&path).unwrap();
    lock_until(&holder, Instant::now()).unwrap();
    let error = lock_until(&waiter, Instant::now() + Duration::from_millis(10)).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    drop(holder);
    lock_until(&waiter, Instant::now()).unwrap();
    fs::remove_file(path).unwrap();
}
