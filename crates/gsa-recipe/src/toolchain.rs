//! Toolchain probes: the GCC build-identity drift gate and the rustc/cargo
//! sanity probe (`docs/design/build-guide.md` "Skip and resume",
//! `docs/design/gsa-contract.md` §B.8 `--allow-broken-rustc`).
//!
//! A recipe's recorded GCC build identity (`<state>/toolchains/<id>`,
//! written only after a successful build + VCS-baseline recording) that is
//! missing or changed forces a clean + rebuild even under `--skip` — stale
//! LTO objects must never survive a compiler identity change (2026-10-08
//! doxygen-git wall: ccache replayed stale LTO bytecode into the tree the
//! drift clean had just produced). The rustc sanity probe compiles a trivial
//! program and starts `cargo` to catch llvm-libs-git-vs-rust-git snapshot
//! ABI skew before any build runs (2026-09-07 – 09 LLVM snapshot recovery;
//! 2026-09-25: the run's own llvm-git install broke rustc after the
//! preflight had passed). A failing probe drives a remediation plan — a
//! narrow force-build chain escalating to the whole `core` group — and the
//! run refuses (rc 3 class, `docs/design/gsa-contract.md` §G.1) only when
//! remediation is impossible or its build failed (2026-10-02 owner rule:
//! remediation-by-rebuild, never abort-while-remediable).
//! `--allow-broken-rustc` skips the probe entirely; that decision belongs to
//! the caller (the CLI wiring), so this module never reads argv.
//!
//! The split is deliberate: policy functions are pure and testable, and the
//! only IO is PATH-resolved subprocesses (`gcc`, `rustc`, `cargo`, `pacman`)
//! plus reads/writes under caller-named directories — integration tests stub
//! the tools on `PATH` and keep all scratch under their own tree. The module
//! never reads `GSA_FAKE_*` (fixture-only vocabulary, contract §D.2).

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use gsa_model::toolchain::Toolchain;

// ─── GCC build-identity drift gate ───────────────────────────────────────────

/// The GCC build identity recorded when no `gcc` is on `PATH` (the fish
/// reference's default behaviour, kept deliberately: a missing compiler is
/// not a refusal — the sentinel is recorded and compared like any other build
/// line, so installing or removing `gcc` later reads as drift and forces the
/// same one-time clean as a compiler upgrade).
pub const GCC_UNAVAILABLE_IDENTITY: &str = "gcc unavailable";

/// The current GCC build identity: the FIRST line of `LC_ALL=C gcc --version`,
/// resolved through `PATH` (never an absolute tool path, so fixtures can stub
/// `gcc`).
///
/// * `gcc` absent from `PATH` → `Ok(`[`GCC_UNAVAILABLE_IDENTITY`]`)`, the
///   fish default (absence is data, not an error).
/// * `gcc` present but `--version` failing or printing nothing → `Err`: the
///   fish builder refused the build ("could not determine the GCC build
///   identity"), and guessing a line here would let a marker freeze an
///   identity that never existed.
///
/// `LC_ALL=C` is pinned so the build line is locale-stable — a locale change
/// must never read as compiler drift.
pub fn gcc_identity() -> io::Result<String> {
    version_line("gcc", "GCC", GCC_UNAVAILABLE_IDENTITY)
}

/// The identity line of one compiler driver (`<program> --version`, first
/// line), with the missing-binary sentinel the caller names.
fn version_line(program: &str, label: &str, unavailable: &str) -> io::Result<String> {
    let output = match Command::new(program)
        .env("LC_ALL", "C")
        .arg("--version")
        .output()
    {
        Ok(output) => output,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(unavailable.to_string()),
        Err(err) => return Err(err),
    };
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "could not determine the {label} build identity ({program} --version exited {})",
            output.status
        )));
    }
    let line = String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .unwrap_or_default()
        .to_string();
    if line.is_empty() {
        return Err(io::Error::other(format!(
            "could not determine the {label} build identity ({program} --version printed nothing)"
        )));
    }
    Ok(line)
}

/// Where the per-recipe GCC identity marker lives:
/// `<state_dir>/toolchains/<recipe_id>` (`docs/design/gsa-contract.md` §J.1).
///
/// The recipe id comes from the topology loader, which already validates its
/// charset — this fn deliberately does not re-sanitise it, because silently
/// rewriting an id would let two ids share one marker.
pub fn marker_path(state_dir: &Path, recipe_id: &str) -> PathBuf {
    state_dir.join("toolchains").join(recipe_id)
}

/// Reads a recorded identity. `Ok(None)` = no marker exists. An unreadable
/// marker is `Err`, and [`check_identity`] collapses that to
/// [`IdentityState::Missing`] — always fail toward the one-time clean, never
/// toward "unchanged".
pub fn read_marker(state_dir: &Path, recipe_id: &str) -> io::Result<Option<String>> {
    match fs::read_to_string(marker_path(state_dir, recipe_id)) {
        Ok(contents) => Ok(Some(contents.trim_end_matches(['\n', '\r']).to_string())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Records the current identity for `recipe_id`.
///
/// CALLER CONTRACT — the gate's whole point (`docs/design/build-guide.md` "Skip and
/// resume"): call this ONLY after the build succeeded AND its VCS revision
/// baseline has been recorded. A failed attempt must leave the previous
/// marker (or none) so the retry drifts again and re-cleans;
/// `tests/toolchain-drift.sh` pins exactly that. Nothing in this module
/// writes a marker on any other path.
///
/// The write is atomic (`<marker>.tmp.<pid>` + rename, mirroring the fish
/// `record_package_toolchain`) — a half-written marker must never read as
/// "unchanged". The build-user ownership gate (`docs/design/gsa-contract.md` §J.5)
/// is the wiring's to enforce around this call; this fn writes as the current
/// process user.
pub fn write_marker(state_dir: &Path, recipe_id: &str, identity: &str) -> io::Result<()> {
    if identity.is_empty() || identity.contains('\n') || identity.contains('\r') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "GCC build identity must be a single non-empty line",
        ));
    }
    let path = marker_path(state_dir, recipe_id);
    let dir = path
        .parent()
        .expect("marker_path always yields <state>/toolchains/<id>");
    fs::create_dir_all(dir)?;
    let temporary = PathBuf::from(format!("{}.tmp.{}", path.display(), std::process::id()));
    let mut data = String::new();
    data.push_str(identity);
    data.push('\n');
    fs::write(&temporary, data)?;
    fs::rename(&temporary, &path).map_err(|err| {
        let _ = fs::remove_file(&temporary);
        err
    })
}

/// The drift-gate verdict, decided BEFORE any `--skip` decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdentityState {
    /// The recorded build line equals the current one — cached trees stay.
    Unchanged,
    /// The marker exists but its content is not exactly the current build
    /// line (the retired fish marker carried a recipe-path line too; any
    /// content mismatch is drift).
    Drifted {
        /// The marker content as read.
        previous: String,
        /// The build line measured now.
        current: String,
        /// Which component changed across compatible marker formats.
        reason: &'static str,
    },
    /// No readable marker — the one-time clean. A new state directory causes
    /// one clean per selected recipe BY DESIGN: relocating `GSA_STATE_DIR` is
    /// an intentional invalidation, not an accident.
    Missing,
}

impl IdentityState {
    /// Whether the wiring must clean + rebuild the recipe even under
    /// `--skip` — everything except [`IdentityState::Unchanged`].
    pub fn forces_clean_rebuild(&self) -> bool {
        !matches!(self, IdentityState::Unchanged)
    }
}

impl fmt::Display for IdentityState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IdentityState::Unchanged => write!(f, "build identity unchanged"),
            IdentityState::Drifted {
                previous,
                current,
                reason,
            } => write!(
                f,
                "build identity changed ({reason}); cleaning cached build artifacts \
                 (previous: {previous}; current: {current})"
            ),
            IdentityState::Missing => write!(
                f,
                "build identity missing; cleaning cached build artifacts (one-time clean)"
            ),
        }
    }
}

fn identity_change(previous: &str, current: &str, legacy: Option<&str>) -> &'static str {
    fn parts(value: &str) -> Option<(&str, &str, &str)> {
        let mut fields = value.split('|');
        match (fields.next(), fields.next(), fields.next(), fields.next()) {
            (Some(family), Some(version), Some(digest), None)
                if matches!(family, "gcc" | "clang")
                    && digest.len() == 64
                    && digest.bytes().all(|byte| byte.is_ascii_hexdigit()) =>
            {
                Some((family, version, digest))
            }
            _ => None,
        }
    }

    let legacy_digest = legacy.and_then(parts).map(|(_, _, digest)| digest);
    match (parts(previous), parts(current)) {
        (Some((before, _, _)), Some((after, _, _))) if before != after => "compiler family changed",
        (Some((_, before, _)), Some((_, after, _))) if before == after => {
            "build configuration changed"
        }
        (Some((_, _, before)), Some((_, _, after)))
            if before == after || Some(before) == legacy_digest =>
        {
            "compiler version changed"
        }
        (Some(_), Some(_)) => "compiler version and build configuration changed",
        _ => "saved identity has an older or invalid format",
    }
}

/// The drift verdict for `recipe_id` against `current_identity` (obtained
/// from [`gcc_identity`]). Marker IO failure reads as
/// [`IdentityState::Missing`] — the safe direction.
pub fn check_identity(state_dir: &Path, recipe_id: &str, current_identity: &str) -> IdentityState {
    check_marker(state_dir, recipe_id, current_identity, None)
}

fn check_marker(
    state_dir: &Path,
    recipe_id: &str,
    current_identity: &str,
    legacy_identity: Option<&str>,
) -> IdentityState {
    match read_marker(state_dir, recipe_id) {
        Ok(Some(previous))
            if previous == current_identity || Some(previous.as_str()) == legacy_identity =>
        {
            IdentityState::Unchanged
        }
        Ok(Some(previous)) => IdentityState::Drifted {
            reason: identity_change(&previous, current_identity, legacy_identity),
            previous,
            current: current_identity.to_string(),
        },
        Ok(None) | Err(_) => IdentityState::Missing,
    }
}

// ─── Drift-clean targets ─────────────────────────────────────────────────────

/// Everything an identity-drift clean of one recipe removes, as DATA: the
/// wiring performs the deletion — this module deletes no build artifacts.
/// That split is deliberate: the deletion site must run the ref-queryability
/// guard first (see [`clean_targets`]) and owns the error/UI channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanTargets {
    /// The `src/`, `pkg/`, `build/` trees at the recipe dir — listed whether
    /// or not they exist (`rm -rf` semantics, mirroring the fish clean).
    pub trees: Vec<PathBuf>,
    /// Existing top-level `*.pkg.tar.zst` archives of the recipe dir.
    pub archives: Vec<PathBuf>,
    /// Existing top-level `*.gsa-vcs-revisions` VCS revision records
    /// (the archives' baselines). The fish find names the narrower
    /// `*.pkg.tar.zst.gsa-vcs-revisions`; this engine sweeps every
    /// `.gsa-vcs-revisions` ending — an in-flight `*.gsa-vcs-revisions.tmp.*`
    /// manifest does not match that ending and belongs to the stale-runtime
    /// sweeper, not to a recipe clean.
    pub sidecars: Vec<PathBuf>,
}

/// Computes one recipe's drift-clean targets: the recipe-dir half (top level
/// only — the trees cover their own recursion; classification mirrors `find
/// -maxdepth 1 -type f`) plus the W4 half (§J.2) — the live trees at
/// `<build_dir>/<pkgbase>` and `<pkgdir>/<pkgbase>`, and this recipe's
/// archives + baselines in the shared `PKGDEST`. The shared half is
/// NAME-TRUTH filtered (exact output names + this recipe's version key,
/// never a filename prefix — a `python` clean may not touch
/// `python-attrs`): an unestablishable output set or version skips that
/// half entirely rather than deleting someone else's evidence. An unestablished
/// pkgbase prevents cleaning the shared build trees and is an error.
/// The recipe-dir scan stays: old trees and fixture stubs
/// still write there (contract §J.2).
///
/// ORDERING HARD RULE for the wiring (`docs/design/build-guide.md` "Skip and
/// resume"): when `--skip` might skip this recipe's current-mtime VCS
/// archive, resolve the selected refs BEFORE running this clean — an
/// unreachable ref must refuse while the archive and its VCS baseline still
/// exist. Cleaning first destroys the evidence the refusal needs.
pub fn clean_targets(recipe_dir: &Path) -> io::Result<CleanTargets> {
    // The layout is REQUIRED, not best-effort: degrading to the recipe-dir
    // half is exactly the silent prune-that-stops-covering-the-cache this
    // wrapper replaced (the sibling at `gsa-cli/src/build.rs`). The caller
    // names the failure and deletes nothing.
    let layout = gsa_model::config::build_layout_for_run()
        .map_err(|error| io::Error::new(io::ErrorKind::Other, error))?;
    clean_targets_in(recipe_dir, Some(&layout))
}

/// [`clean_targets`] against a given layout (`None` = recipe-dir half only).
/// The pure seam tests pin both halves through.
pub fn clean_targets_in(
    recipe_dir: &Path,
    layout: Option<&gsa_model::config::BuildLayout>,
) -> io::Result<CleanTargets> {
    let mut archives = Vec::new();
    let mut sidecars = Vec::new();
    for entry in fs::read_dir(recipe_dir)? {
        let entry = entry?;
        // `-type f` semantics: a symlinked archive is not a regular file and
        // the fish clean did not delete it either.
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.ends_with(".gsa-vcs-revisions") {
            sidecars.push(entry.path());
        } else if name.ends_with(".pkg.tar.zst") {
            archives.push(entry.path());
        }
    }
    let mut trees = vec![
        recipe_dir.join("src"),
        recipe_dir.join("pkg"),
        recipe_dir.join("build"),
    ];
    // The W4 half: live trees plus name-truth shared-PKGDEST artifacts.
    if let Some(layout) = layout {
        let base = crate::freshness::cleanup_pkgbase(recipe_dir)
            .map_err(|error| io::Error::other(error.to_string()))?;
        trees.push(layout.builddir.join(&base));
        trees.push(layout.pkgdir.join(&base));
        if let (Ok(outputs), Ok((pv, pr))) = (
            crate::freshness::expected_output_names(recipe_dir),
            crate::freshness::current_version_key(recipe_dir),
        ) {
            let entries = match fs::read_dir(&layout.pkgdest) {
                Ok(entries) => Some(entries),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => {
                    return Err(io::Error::new(
                        error.kind(),
                        format!("cannot scan {}: {error}", layout.pkgdest.display()),
                    ));
                }
            };
            if let Some(entries) = entries {
                for entry in entries {
                    let entry = entry?;
                    let file_type = entry.file_type()?;
                    if !file_type.is_file() {
                        continue;
                    }
                    let path = entry.path();
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    let is_sidecar = name.ends_with(".pkg.tar.zst.gsa-vcs-revisions");
                    let is_archive = name.ends_with(".pkg.tar.zst");
                    if !is_sidecar && !is_archive {
                        continue;
                    }
                    // The sidecar shares its archive's identity.
                    let stem = if is_sidecar {
                        path.with_extension("")
                    } else {
                        path.clone()
                    };
                    if !outputs
                        .iter()
                        .any(|o| crate::freshness::archive_matches_output(&stem, o, &pv, &pr))
                    {
                        continue;
                    }
                    if is_sidecar {
                        sidecars.push(path);
                    } else {
                        archives.push(path);
                    }
                }
            }
        }
    }
    archives.sort();
    sidecars.sort();
    Ok(CleanTargets {
        trees,
        archives,
        sidecars,
    })
}

// ─── rustc/cargo sanity probe ────────────────────────────────────────────────

/// Outcome of [`rustc_sanity_probe`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeStatus {
    /// The trivial compile and the cargo probe both succeeded — the toolchain
    /// is sane for this run.
    Ok,
    /// The probe does not engage: house `rust-git` is not installed (a distro
    /// rustc cannot be broken by an llvm-libs-git snapshot), or `rustc` is
    /// not on `PATH`.
    Skipped {
        /// Why the probe did not engage (operator-facing, log it).
        reason: String,
    },
    /// The toolchain is broken (or its probe scratch could not be managed).
    Failed {
        /// Operator-facing diagnosis: the llvm-libs-git/rust-git skew
        /// explanation, the recovery options, the `--allow-broken-rustc`
        /// bypass, and the captured tool output.
        detail: String,
    },
}

/// The one sanitisation rule the probe scratch name needs (kept verbatim from
/// the fish reference, 2026-09-07): rustc derives the crate name from the
/// output file, so only `[A-Za-z0-9_]` may appear in the per-user tag — every
/// other character becomes one `_`.
pub fn sanitize_user_tag(user: &str) -> String {
    user.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The per-user probe scratch base under `tmpdir`:
/// `<tmpdir>/build_all_rustc_probe_<sanitized user>`. The user tag makes
/// user-mode and root-mode probe files disjoint by name — `/tmp`'s sticky
/// bit plus `fs.protected_regular=2` means even root cannot redirect over
/// another user's file, so name collisions must be impossible by
/// construction.
pub fn probe_scratch_base(tmpdir: &Path, user: &str) -> PathBuf {
    tmpdir.join(format!("build_all_rustc_probe_{}", sanitize_user_tag(user)))
}

/// The runtime scratch base: `$TMPDIR` (honoured exactly like the fish
/// reference; falls back to the platform temp dir) + [`probe_scratch_base`]
/// with `$USER` as the tag (`user` when unset). The wiring may instead call
/// [`probe_scratch_base`] with its resolved build user (`id -un`, or
/// `$SUDO_USER` under a root supervisor) — user resolution is ownership
/// policy and stays out of this module.
pub fn resolve_probe_scratch() -> PathBuf {
    let tmpdir = std::env::var_os("TMPDIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let user = std::env::var("USER")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "user".to_string());
    probe_scratch_base(&tmpdir, &user)
}

/// `command -v` semantics for one program name: some `PATH` entry holds a
/// regular executable file of that name. PATH is resolved here (never an
/// absolute tool path) so fixtures can stub or withhold tools per test.
///
/// Public because it is the ONE PATH lookup the engine has: makepkg's own
/// prerequisite probe (`gsa_build::prereq`) asks `type -p <tool>` about the
/// same PATH the compiler probes read, and a second copy of these semantics
/// is how two answers to one question drift apart.
pub fn on_path(program: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;

    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| {
        fs::metadata(dir.join(program))
            .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    })
}

/// The two scratch files the probe owns, derived from the base the way the
/// fish reference names them (`<base>.rs`, `<base>.bin`).
fn probe_paths(scratch_base: &Path) -> (PathBuf, PathBuf) {
    let mut source = scratch_base.as_os_str().to_owned();
    source.push(".rs");
    let mut binary = scratch_base.as_os_str().to_owned();
    binary.push(".bin");
    (PathBuf::from(source), PathBuf::from(binary))
}

fn status_text(status: &std::process::ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("exit status {code}"),
        None => "no exit status (signal termination)".to_string(),
    }
}

/// The shared ABI-skew diagnosis (the fish `check_rustc_sanity` text, kept
/// loud — the probe's verbatim incident message is part of the log contract,
/// `tests/toolchain-remediation.sh` asserts it). Every `Failed` detail embeds
/// it so no failure rendering can drop the recovery options.
const SKEW_NOTE: &str = "Almost certainly llvm-libs-git is NEWER than rust-git (LLVM snapshots have
no stable C++ ABI — see the 2026-09-07 – 09 incident record in the maintainer's
private warehouse). Every build using rustc in this run would fail or
miscompile.
Recovery: rebuild rust-git — its bootstrap uses the DOWNLOADED official
stage0, so no working system rustc is needed (gsa -S --leaf rust-git; for a
direct makepkg use a scratch copy of the recipe OUTSIDE the repo — an
in-tree build collides with the engine's own Rust workspace). LAST resort:
downgrade-rebuild llvm-libs at the snapshot rust-git was built against
(old version in /var/log/pacman.log; the procedure is in the maintainer's
private warehouse).
Bypass anyway: --allow-broken-rustc";

/// Removes the probe scratch (rm -f semantics) and folds any leftover into
/// the verdict: a leaked per-user probe file is exactly the user/root
/// collision hazard the per-user naming exists to prevent, so a probe that
/// otherwise passed still fails loudly rather than leaking silently (the fish
/// reference only warned — it had a UI channel; [`ProbeStatus`] is the only
/// channel here).
fn finish_probe(verdict: ProbeStatus, files: &[&Path]) -> ProbeStatus {
    let mut leftovers = Vec::new();
    for path in files {
        if path.exists() {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(err) => leftovers.push(format!("{} ({err})", path.display())),
            }
        }
    }
    if leftovers.is_empty() {
        return verdict;
    }
    let note = format!(
        "probe scratch could not be removed: {}",
        leftovers.join(", ")
    );
    match verdict {
        ProbeStatus::Failed { detail } => ProbeStatus::Failed {
            detail: format!("{detail}\n{note}"),
        },
        ProbeStatus::Skipped { reason } => ProbeStatus::Skipped {
            reason: format!("{reason}; {note}"),
        },
        ProbeStatus::Ok => ProbeStatus::Failed {
            detail: format!(
                "rustc sanity probe passed but {note} — refusing rather than leaking a \
                 per-user probe file into TMPDIR (the collision hazard the per-user \
                 naming exists to prevent, 2026-09-07)"
            ),
        },
    }
}

/// The rustc/cargo sanity probe (LLVM-snapshot ABI-skew guard).
///
/// Engagement (mirrors the fish `check_rustc_sanity` gates): the probe runs
/// ONLY when `pacman -Q rust-git` says the house rust-git is installed AND
/// `rustc` resolves on `PATH`; anything else is [`ProbeStatus::Skipped`] — a
/// distro rustc cannot be broken by an llvm-libs-git snapshot. `pacman` and
/// `rustc` are PATH-resolved (never absolute paths), and neither is invoked
/// before its gate passes.
///
/// The exact probes:
/// 1. trivial compile — `fn main() {}` written to `<scratch>.rs`, compiled
///    with `rustc -o <scratch>.bin <scratch>.rs` (the fish invocation,
///    verbatim);
/// 2. `cargo --version` — the documented cargo probe: the cheapest
///    invocation that still executes cargo's full startup path (shared-object
///    loading included), where the same snapshot skew surfaces, while needing
///    no workspace, no registry and no network. rust-git ships cargo, so a
///    cargo that cannot start while rust-git is installed is the same failure
///    class as a rustc that dies on a trivial compile — NOT a skip.
///
/// Scratch: [`resolve_probe_scratch`] (or a caller-chosen base via
/// [`probe_scratch_base`]); both scratch files are removed before returning
/// on every path.
///
/// `--allow-broken-rustc` is the CALLER's decision (contract §B.8: skip the
/// probe entirely as an escape hatch for runs that compile no Rust) — this
/// fn is pure capability and never reads argv or `GSA_FAKE_*`.
pub fn rustc_sanity_probe(scratch_base: &Path) -> ProbeStatus {
    match Command::new("pacman").args(["-Q", "rust-git"]).output() {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            return ProbeStatus::Skipped {
                reason: format!(
                    "house rust-git is not installed (pacman -Q rust-git: {})",
                    status_text(&output.status)
                ),
            };
        }
        Err(err) => {
            return ProbeStatus::Skipped {
                reason: format!(
                    "house rust-git could not be queried ({err}); treating it as not installed"
                ),
            };
        }
    }
    if !on_path("rustc") {
        return ProbeStatus::Skipped {
            reason: "rustc is not on PATH (pacman reports rust-git installed — check PATH)"
                .to_string(),
        };
    }

    let (probe_rs, probe_bin) = probe_paths(scratch_base);
    if let Err(err) = fs::write(&probe_rs, "fn main() {}\n") {
        return ProbeStatus::Failed {
            detail: format!(
                "cannot create rustc sanity probe {}: {err}",
                probe_rs.display()
            ),
        };
    }
    // Hand the scratch source to the build user: the dropped rustc must be
    // able to read it whatever the engine's umask made of it (a root 0600
    // probe would misdiagnose as "rustc is BROKEN").
    if let Err(err) = gsa_model::privilege::own_to_build_user(&probe_rs) {
        return finish_probe(
            ProbeStatus::Failed {
                detail: format!(
                    "cannot hand the rustc sanity probe {} to the build user: {err}",
                    probe_rs.display()
                ),
            },
            &[&probe_rs, &probe_bin],
        );
    }
    let verdict = probe_chain(&probe_rs, &probe_bin);
    finish_probe(verdict, &[&probe_rs, &probe_bin])
}

/// Both subprocess probes, in order: a failing rustc compile short-circuits
/// (cargo state cannot matter more than the compiler dying). Both are
/// build-side compiles and run as the build user via
/// [`gsa_model::privilege::build_command`] — a root run would read
/// `/root/.cargo` and friends, the 2026-10-16 smoke's leaked-HOME shape.
fn probe_chain(probe_rs: &Path, probe_bin: &Path) -> ProbeStatus {
    let compile = gsa_model::privilege::build_command("rustc")
        .arg("-o")
        .arg(probe_bin)
        .arg(probe_rs)
        .output();
    match compile {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return ProbeStatus::Skipped {
                reason: "rustc is not on PATH".to_string(),
            };
        }
        Err(err) => {
            return ProbeStatus::Failed {
                detail: format!(
                    "rustc is BROKEN — cannot run a trivial compile (rustc: {err}).
{SKEW_NOTE}"
                ),
            };
        }
        Ok(output) if !output.status.success() => {
            return ProbeStatus::Failed {
                detail: format!(
                    "rustc is BROKEN — segfaults/heap-corrupts on a trivial compile (rustc {}).
{SKEW_NOTE}
--- rustc stderr ---
{}",
                    status_text(&output.status),
                    String::from_utf8_lossy(&output.stderr).trim()
                ),
            };
        }
        Ok(_) => {}
    }

    match gsa_model::privilege::build_command("cargo").arg("--version").output() {
        Err(err) => ProbeStatus::Failed {
            detail: format!(
                "cargo probe failed — `cargo --version` could not run ({err}) while rust-git is installed.
{SKEW_NOTE}"
            ),
        },
        Ok(output) if output.status.success() => ProbeStatus::Ok,
        Ok(output) => ProbeStatus::Failed {
            detail: format!(
                "cargo probe failed — `cargo --version` did not succeed while rust-git is installed (cargo {}).
{SKEW_NOTE}
--- cargo stderr ---
{}",
                status_text(&output.status),
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        },
    }
}

// ─── Remediation policy (2026-10-02 owner rule) ─────────────────────────────

/// A force-build remediation plan for a failing toolchain probe:
/// remediation-by-rebuild, never abort-while-remediable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Remediation {
    /// Force-build exactly this chain (the implicated consumer) before
    /// anything else compiles with the broken tool.
    Narrow(Vec<String>),
    /// Force-build the whole `core` group — the general tool-clang/llvm
    /// consumer chain, not just rustc. Escalation never repeats a narrow
    /// attempt inside the core phase (`tests/toolchain-remediation.sh`
    /// scenario B pins one narrow attempt, then the whole group).
    Core(Vec<String>),
    /// No chain can be built (empty core roster and no narrow hit): the
    /// caller keeps the refusal contract — [`remediation_refusal_text`], the
    /// rc 3 class (`docs/design/gsa-contract.md` §G.1).
    Impossible,
}

/// The force-build plan for a failing probe (fish `toolchain_remediation_plan`,
/// escalated exactly): [`Remediation::Narrow`] with `chain = [broken_consumer]`
/// only when the broken consumer is non-empty, known to the topology AND a
/// consumer of `toolchain_pkg` in the topology's ABI direction; otherwise the
/// WHOLE `core` group (a consumer walk that fails maps to a `false` oracle —
/// fail closed toward `Core`, never toward a wrongly narrow chain); an empty
/// core roster yields [`Remediation::Impossible`].
///
/// `toolchain_pkg` documents which package the `is_consumer_of_toolchain`
/// oracle is bound to; the wiring closes over it. Mirroring the fish
/// `expand_consumers` closure (whose seed is its own first member), a probe
/// that implicates the toolchain package itself is NARROW when its closure
/// includes it — the oracle, not this fn, decides self-membership.
pub fn remediation_plan(
    toolchain_pkg: &str,
    broken_consumer: &str,
    known: &dyn Fn(&str) -> bool,
    is_consumer_of_toolchain: &dyn Fn(&str) -> bool,
    core_members: &[String],
) -> Remediation {
    debug_assert!(
        !toolchain_pkg.is_empty(),
        "remediation_plan needs a toolchain package to bind its oracles to"
    );
    if !broken_consumer.is_empty()
        && known(broken_consumer)
        && is_consumer_of_toolchain(broken_consumer)
    {
        return Remediation::Narrow(vec![broken_consumer.to_string()]);
    }
    if core_members.is_empty() {
        return Remediation::Impossible;
    }
    Remediation::Core(core_members.to_vec())
}

/// The ONE remaining probe-refusal prose (fish `probe_refusal_text`): used
/// when remediation is impossible or its build failed. Pure text — the caller
/// sets the abort state and stops dispatch, draining in-flight lanes.
pub fn remediation_refusal_text() -> &'static str {
    "  The selection must rebuild rust-git in the same pass before anything
  else compiles with rustc — stopping dispatch, draining in-flight lanes.
  Recovery: rebuild rust-git in the same run (add rust-git to the selection
  and resume with --skip; the force-build jumps the queue — its downloaded
  stage0 bootstrap needs no working system rustc), or as a LAST resort
  downgrade-rebuild llvm-libs at the snapshot rust-git was built against.
"
}

/// Makes remediation targets dispatchable mid-run (fish
/// `force_queue_packages`): appends each `targets` id not already queued,
/// preserving existing order — ids already queued keep their topological
/// position. Returns how many ids were appended. The scheduler wires this
/// into its dispatch order AND its run-record order (the two lists the fish
/// builder appends to together), which is why the helper is order-only here.
pub fn force_queue(queue: &mut Vec<String>, targets: &[String]) -> usize {
    let mut added = 0;
    for target in targets {
        if !queue.contains(target) {
            queue.push(target.clone());
            added += 1;
        }
    }
    added
}

// ─── toolchain selection (contract §B.11) ────────────────────────────────────

/// The compiler family a lane is configured for, plus the rung that decided
/// it — the two things a lane log line and a refusal must name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedToolchain {
    pub toolchain: Toolchain,
    pub source: &'static str,
}

impl SelectedToolchain {
    pub fn log_line(&self) -> String {
        format!("toolchain {} ({})", self.toolchain, self.source)
    }
}

/// What the PKGBUILD scan found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inference {
    /// One family's markers, with the evidence that named it.
    One(Toolchain, Vec<String>),
    /// No explicit driver marker: the set default applies.
    None,
    /// Both families named: a guess here would configure half the build with
    /// the wrong flag set, so the caller refuses instead.
    Ambiguous {
        clang: Vec<String>,
        gcc: Vec<String>,
    },
}

/// Resolve one recipe's compiler family (contract §B.11).
///
/// Order: the run's `--toolchain` beats the topology record's `toolchain=`
/// tag, which beats the PKGBUILD inference, which beats the set's `gcc`
/// default. A decision always beats a guess — the scan is only consulted when
/// neither the flag nor the record spoke.
pub fn select(
    recipe_id: &str,
    override_toolchain: Option<Toolchain>,
    declared: Option<Toolchain>,
    pkgbuild: &str,
) -> Result<SelectedToolchain, String> {
    if let Some(toolchain) = override_toolchain {
        return Ok(SelectedToolchain {
            toolchain,
            source: "--toolchain",
        });
    }
    if let Some(toolchain) = declared {
        return Ok(SelectedToolchain {
            toolchain,
            source: "the topology record",
        });
    }
    match infer(pkgbuild) {
        Inference::One(toolchain, _) => Ok(SelectedToolchain {
            toolchain,
            source: "the PKGBUILD scan",
        }),
        Inference::None => Ok(SelectedToolchain {
            toolchain: Toolchain::DEFAULT,
            source: "the built-in default",
        }),
        Inference::Ambiguous { clang, gcc } => Err(format!(
            "recipe {recipe_id} names both compilers (clang: {}; gcc: {}) — declare `toolchain=gcc` or `toolchain=clang` in its topology record, or pass --toolchain",
            clang.join(", "),
            gcc.join(", ")
        )),
    }
}

/// The `CC`/`CXX` a lane exports for its decided family, or `None` when the
/// PKGBUILD names a driver itself.
///
/// The flag (`--toolchain`) and the topology tag SELECT the family, but a
/// lane used to configure only the flag body: a recipe that never set a
/// driver still built with the host's `cc` (often gcc under a clang
/// selection). Exporting the family's driver makes the decision real; a
/// PKGBUILD that names its own driver keeps it — overriding a deliberate
/// `CC=...` would be the same class of surprise in reverse (blind review
/// 2026-11-11, F).
pub fn driver_env(family: Toolchain, pkgbuild: &str) -> Option<(&'static str, &'static str)> {
    if !matches!(infer(pkgbuild), Inference::None) {
        return None;
    }
    match family {
        Toolchain::Clang => Some(("clang", "clang++")),
        Toolchain::Gcc => Some(("gcc", "g++")),
    }
}

/// Driver markers that pin a family explicitly. Deliberately narrow: a
/// `clang` entry in `makedepends` is NOT enough (bindgen and BPF helpers need
/// clang while the C/C++ build stays gcc), so only an explicit driver
/// assignment counts.
const CLANG_MARKERS: [&str; 8] = [
    "CC=clang",
    "CXX=clang++",
    "CC=\"clang\"",
    "CXX=\"clang++\"",
    "-DCMAKE_C_COMPILER=clang",
    "-DCMAKE_CXX_COMPILER=clang++",
    "--cc=clang",
    "--cxx=clang++",
];
const GCC_MARKERS: [&str; 6] = [
    "CC=gcc",
    "CXX=g++",
    "-DCMAKE_C_COMPILER=gcc",
    "-DCMAKE_CXX_COMPILER=g++",
    "--cc=gcc",
    "--cxx=g++",
];

/// Infer the family from a PKGBUILD's text (read-only: no shell evaluation,
/// comment lines skipped). Any explicit driver marker the build uses is
/// visible here even inside a function body, which the top-level scan cannot
/// see — that is why this reads the raw text rather than `PkgbuildScan`.
pub fn infer(pkgbuild: &str) -> Inference {
    let mut clang = Vec::new();
    let mut gcc = Vec::new();
    for raw in pkgbuild.lines() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        for marker in CLANG_MARKERS {
            if line.contains(marker) && !clang.iter().any(|m| m == marker) {
                clang.push(marker.to_string());
            }
        }
        for marker in GCC_MARKERS {
            // `CC=gcc` is a substring of nothing in the clang set, but
            // `--cc=gcc` would match the broader `--cc=` shape; the explicit
            // arrays keep the families disjoint.
            if line.contains(marker) && !gcc.iter().any(|m| m == marker) {
                gcc.push(marker.to_string());
            }
        }
    }
    match (clang.is_empty(), gcc.is_empty()) {
        (false, true) => Inference::One(Toolchain::Clang, clang),
        (true, false) => Inference::One(Toolchain::Gcc, gcc),
        (false, false) => Inference::Ambiguous { clang, gcc },
        (true, true) => Inference::None,
    }
}

/// Drop a shell comment: everything from a `#` that starts a word. A `#`
/// inside a quoted string (a URL fragment, a patch name) does not start a
/// comment, which the preceding-character test approximates without a parser.
fn strip_comment(line: &str) -> &str {
    if line.trim_start().starts_with('#') {
        return "";
    }
    let bytes = line.as_bytes();
    let mut idx = 0;
    while let Some(pos) = line[idx..].find('#') {
        let at = idx + pos;
        let prev = at.checked_sub(1).map(|i| bytes[i]);
        if matches!(prev, None | Some(b' ') | Some(b'\t')) {
            return &line[..at];
        }
        idx = at + 1;
    }
    line
}

#[cfg(test)]
mod selection_tests {
    use super::*;

    #[test]
    fn a_flag_beats_a_tag_beats_the_scan_beats_the_default() {
        let clang_build = "build() {\n  CC=clang make\n}\n";
        assert_eq!(
            select(
                "demo",
                Some(Toolchain::Gcc),
                Some(Toolchain::Clang),
                clang_build
            )
            .unwrap(),
            SelectedToolchain {
                toolchain: Toolchain::Gcc,
                source: "--toolchain"
            }
        );
        assert_eq!(
            select("demo", None, Some(Toolchain::Clang), "CC=gcc make\n")
                .unwrap()
                .toolchain,
            Toolchain::Clang
        );
        let scanned = select("demo", None, None, clang_build).unwrap();
        assert_eq!(scanned.toolchain, Toolchain::Clang);
        assert_eq!(scanned.source, "the PKGBUILD scan");
        assert_eq!(
            select("demo", None, None, "make\n").unwrap(),
            SelectedToolchain {
                toolchain: Toolchain::DEFAULT,
                source: "the built-in default"
            }
        );
    }

    #[test]
    fn a_decided_family_exports_its_driver_unless_the_recipe_names_one() {
        // `--toolchain clang` on a driverless recipe: the lane exports the
        // driver, or the build keeps the host's `cc` (blind review F).
        assert_eq!(
            driver_env(Toolchain::Clang, "build() {\n  make\n}\n"),
            Some(("clang", "clang++"))
        );
        assert_eq!(
            driver_env(Toolchain::Gcc, "build() {\n  make\n}\n"),
            Some(("gcc", "g++"))
        );
        // A recipe that names its own driver keeps it — even the other family.
        assert_eq!(
            driver_env(Toolchain::Gcc, "build() {\n  CC=clang make\n}\n"),
            None
        );
        assert_eq!(
            driver_env(Toolchain::Clang, "build() {\n  CC=gcc make\n}\n"),
            None
        );
    }

    #[test]
    fn two_families_refuse_naming_the_recipe_and_both_markers() {
        let both = "prepare() {\n  CC=clang ./configure\n  CXX=g++ make\n}\n";
        let err = select("demo", None, None, both).unwrap_err();
        assert!(err.contains("demo"), "{err}");
        assert!(err.contains("CC=clang"), "{err}");
        assert!(err.contains("CXX=g++"), "{err}");
        assert!(err.contains("toolchain=gcc"), "{err}");
    }

    #[test]
    fn comments_are_not_evidence() {
        let commented = "# CC=clang is what we do NOT use\nbuild() {\n  make\n}\n";
        assert_eq!(infer(commented), Inference::None);
        // An inline comment after a word boundary is dropped too.
        assert_eq!(
            select("demo", None, None, "make # CC=clang\n")
                .unwrap()
                .toolchain,
            Toolchain::DEFAULT
        );
        // A `#` inside a word (a URL fragment) is not a comment start.
        assert_eq!(strip_comment("source=(x#y)"), "source=(x#y)");
    }

    #[test]
    fn a_clang_makedepends_alone_is_not_a_clang_build() {
        // rust bindgen and BPF helpers need clang while the C/C++ build stays
        // gcc: only an explicit driver marker may decide the lane's config.
        assert_eq!(infer("makedepends=(clang rust)\n"), Inference::None);
    }
}

/// The sentinel recorded when the selected compiler is absent from `PATH`
/// (clang's twin of [`GCC_UNAVAILABLE_IDENTITY`]: absence is data, so
/// installing the compiler later reads as drift and forces one clean).
pub const CLANG_UNAVAILABLE_IDENTITY: &str = "clang unavailable";

/// The missing-driver sentinel of one family, when its compiler is absent.
/// A caller that must not certify a toolchain the host cannot run asks here
/// instead of pattern-matching the identity string it was handed.
pub fn unavailable_sentinel(toolchain: Toolchain) -> Option<&'static str> {
    match toolchain {
        Toolchain::Gcc => Some(GCC_UNAVAILABLE_IDENTITY),
        Toolchain::Clang => Some(CLANG_UNAVAILABLE_IDENTITY),
    }
}

/// The compiler version line for the selected family.
pub fn compiler_identity(toolchain: Toolchain) -> io::Result<String> {
    match toolchain {
        Toolchain::Gcc => gcc_identity(),
        Toolchain::Clang => version_line("clang", "clang", CLANG_UNAVAILABLE_IDENTITY),
    }
}

/// The full build identity a marker records (rule 6, contract §B.11):
/// `<toolchain>|<compiler version line>|<sha256 of the effective config>`.
///
/// The config digest is the piece rule 6 queued: editing
/// `/etc/gsa/gcc-makepkg.conf` changes the identity, which forces the
/// one-time clean — without it a flag edit silently reused stale LTO objects
/// (the 2026-10-08 doxygen-git class). The digest covers the site files'
/// BYTES as well as their paths: the composite only names them.
pub fn build_identity(toolchain: Toolchain) -> io::Result<String> {
    Ok(build_identities(toolchain)?.current)
}

/// Canonical and historical marker values derived from the same input reads.
pub struct BuildIdentities {
    current: String,
    legacy: String,
}

impl BuildIdentities {
    pub fn current(&self) -> &str {
        &self.current
    }

    pub fn check(&self, state_dir: &Path, recipe_id: &str) -> IdentityState {
        check_marker(state_dir, recipe_id, &self.current, Some(&self.legacy))
    }
}

pub fn build_identities(toolchain: Toolchain) -> io::Result<BuildIdentities> {
    let version = compiler_identity(toolchain)?;
    let (_, sources) =
        gsa_model::config::makepkg_conf_sources(toolchain).map_err(io::Error::other)?;
    let (current, legacy) = digest_of(toolchain, &sources)?;
    Ok(BuildIdentities {
        current: format!("{toolchain}|{version}|{current}"),
        legacy: format!("{toolchain}|{version}|{legacy}"),
    })
}

/// `bash -n` over one site config: the composite is shell, so a file it
/// cannot source is a named refusal (which the identity callers turn into
/// `toolchain-identity`/`toolchain-unavailable`), never a degraded build.
fn syntax_check(path: &std::path::Path) -> io::Result<()> {
    let output = Command::new("bash")
        .env("LC_ALL", "C")
        .arg("-n")
        .arg(path)
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&output.stderr);
    Err(io::Error::other(format!(
        "site config {} is not valid shell ({})",
        path.display(),
        detail.lines().next().unwrap_or("bash -n failed").trim()
    )))
}

/// The composite only NAMES its site files (`[ -r … ] && source …`), so
/// hashing it alone left `/etc/gsa/<family>-makepkg.conf` edits invisible —
/// the documented way to reverse a shipped decision kept every stale marker.
/// Path, presence and content are hashed in source order; a present-but-
/// unreadable file is an error, never a silent "absent" (rule 71).
fn digest_of(toolchain: Toolchain, sources: &[std::path::PathBuf]) -> io::Result<(String, String)> {
    use sha2::{Digest, Sha256};
    // The gsa.conf appended-flag levers are part of the composite (and of the
    // effective build), so they are part of the identity: editing
    // `extra_cflags` forces the one-time clean exactly like a site-body edit.
    let flags = gsa_model::config::extra_build_flags()
        .map_err(|e| io::Error::other(format!("cannot resolve gsa.conf build flags: {e}")))?;
    let (build, legacy) = gsa_model::makepkg_conf::identity_configs(toolchain, sources, &flags);
    let mut hashers = [
        Sha256::new_with_prefix(build),
        Sha256::new_with_prefix(legacy),
    ];
    for source in sources {
        let path = source.display().to_string();
        for hasher in &mut hashers {
            hasher.update(path.as_bytes());
            hasher.update([0]);
        }
        match std::fs::read(source) {
            Ok(bytes) => {
                // Hash the bytes AND prove they parse: the composite sources
                // a site file inside a `[ -r ] &&` chain, where a syntax
                // error aborts only that file and the lane builds with the
                // floor body — a silently different build behind
                // `outcome: success` (blind review, 2026-11-11).
                syntax_check(source)?;
                for hasher in &mut hashers {
                    hasher.update([1]);
                    hasher.update(&bytes);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                for hasher in &mut hashers {
                    hasher.update([2]);
                }
            }
            Err(error) => {
                return Err(io::Error::other(format!(
                    "cannot read site config {}: {error}",
                    source.display()
                )));
            }
        }
    }
    let [build, legacy] = hashers.map(|hasher| format!("{:x}", hasher.finalize()));
    Ok((build, legacy))
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    #[test]
    fn the_identity_folds_in_the_toolchain_and_the_config_bytes() {
        let gcc = build_identity(Toolchain::Gcc).expect("a resolvable host config");
        let clang = build_identity(Toolchain::Clang).expect("a resolvable host config");
        assert!(gcc.starts_with("gcc|"), "{gcc}");
        assert!(clang.starts_with("clang|"), "{clang}");
        // Three fields, single line — the marker's own write contract.
        assert_eq!(gcc.matches('|').count(), 2, "{gcc}");
        assert!(!gcc.contains('\n'));
        // The digest field is 64 hex characters.
        let digest = gcc.rsplit('|').next().unwrap();
        assert_eq!(digest.len(), 64, "{gcc}");
        assert!(digest.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn cache_digest_ignores_only_the_engine_packager_stamp() {
        let toolchain = Toolchain::Gcc;
        let (_, sources) = gsa_model::config::makepkg_conf_sources(toolchain).unwrap();
        let flags = gsa_model::config::extra_build_flags().unwrap();
        let rendered = gsa_model::makepkg_conf::render_with(toolchain, &sources, &flags);
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(rendered);
        for source in &sources {
            hasher.update(source.display().to_string());
            hasher.update([0]);
            match std::fs::read(source) {
                Ok(bytes) => {
                    hasher.update([1]);
                    hasher.update(bytes);
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => hasher.update([2]),
                Err(error) => panic!("{error}"),
            }
        }
        let legacy = format!("gcc|{}|{:x}", gcc_identity().unwrap(), hasher.finalize());
        let identities = build_identities(toolchain).unwrap();
        assert_ne!(identities.current(), legacy);
        let state =
            std::env::temp_dir().join(format!("gsa-packager-marker-{}", std::process::id()));
        write_marker(&state, "fixture", &legacy).unwrap();
        assert_eq!(
            identities.check(&state, "fixture"),
            IdentityState::Unchanged
        );
        write_marker(&state, "fixture", identities.current()).unwrap();
        assert_eq!(
            identities.check(&state, "fixture"),
            IdentityState::Unchanged
        );
        let unrelated = format!("gcc|other compiler|{}", "0".repeat(64));
        write_marker(&state, "fixture", &unrelated).unwrap();
        assert!(identities.check(&state, "fixture").forces_clean_rebuild());
        fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn stamped_marker_with_an_older_compiler_reports_only_version_drift() {
        let state = std::env::temp_dir().join(format!("gsa-packager-drift-{}", std::process::id()));
        let canonical_digest = "a".repeat(64);
        let stamped_digest = "b".repeat(64);
        let identities = BuildIdentities {
            current: format!("gcc|GCC 17|{canonical_digest}"),
            legacy: format!("gcc|GCC 17|{stamped_digest}"),
        };
        let previous = format!("gcc|GCC 16|{stamped_digest}");
        write_marker(&state, "fixture", &previous).unwrap();
        let verdict = identities.check(&state, "fixture");
        fs::remove_dir_all(state).unwrap();
        assert!(verdict.forces_clean_rebuild());
        assert!(verdict
            .to_string()
            .starts_with("build identity changed (compiler version changed)"));
        assert!(verdict.to_string().contains(&previous));
    }

    #[test]
    fn a_config_edit_moves_the_identity() {
        // The mechanism the drift gate rests on: same compiler, different
        // bytes => different marker => one clean. A SITE FILE's content must
        // count, not just its path — `/etc/gsa/<family>-makepkg.conf` is the
        // documented way to reverse a shipped decision, so an in-place edit
        // that left the identity alone would keep every stale marker (rule 6).
        let dir = std::env::temp_dir().join(format!(
            "gsa-identity-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let site = dir.join("gcc-makepkg.conf");
        let sources = vec![site.clone()];

        std::fs::write(&site, "CFLAGS+=\" -O1\"\n").expect("write site file");
        let a = digest_of(Toolchain::Gcc, &sources).expect("digest a");
        std::fs::write(&site, "CFLAGS+=\" -O2\"\n").expect("rewrite site file");
        let b = digest_of(Toolchain::Gcc, &sources).expect("digest b");
        assert_ne!(a, b, "a site-file content edit must move the identity");

        // Same path, file gone: "missing" is a legal rung and must not read as
        // the bytes it used to have.
        std::fs::remove_file(&site).expect("remove site file");
        let missing = digest_of(Toolchain::Gcc, &sources).expect("digest missing");
        assert_ne!(missing, b, "a removed site file must move the identity");

        // A different path with identical bytes is a different lane config.
        let other = dir.join("other.conf");
        std::fs::write(&other, "CFLAGS+=\" -O2\"\n").expect("write other");
        let elsewhere = digest_of(Toolchain::Gcc, &[other]).expect("digest other");
        assert_ne!(elsewhere, b, "the path is part of the lane's config");

        std::fs::remove_dir_all(&dir).expect("cleanup");
    }
}
