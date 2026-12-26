//! Version-sync providers and checksum anchoring (`gsa -Syu`;
//! `docs/design/gsa-contract.md` §B.4, `docs/design/build-guide.md` "Stable version sync and
//! checksum verification", `AGENTS.md` rule 18).
//!
//! Providers: Arch official (`pacman -Si` + the official packaging repo's
//! `.SRCINFO` anchor) for untagged `packages/stable` recipes, and the
//! opted-in nvchecker path (`version-sync=nvchecker` topology tag;
//! `.nvchecker.toml` alone stays report-only) with AUR `.SRCINFO` and GitHub
//! release-digest sections. Rule 18: checksums anchor to the authority the
//! value came from — a provider that yields a new version must also anchor
//! the new source checksums from that same provider. A published-checksum
//! disagreement is an integrity stop that restores the recipe byte-for-byte;
//! a provider outage is a deferral (`anchoring-refused`,
//! `source-unfetchable`), never an invented version. Every rewrite is
//! transactional (snapshot → staged writes → one tmp+mv publish) and left
//! uncommitted in the working tree.
//!
//! Architecture of this module:
//!
//! * [`VersionProvider`] is the injection seam: the production handles
//!   ([`ArchOfficial`], [`AurProvider`], [`GithubProvider`]) shell out to
//!   `pacman`, `curl`, `nvchecker` and `git` through `PATH`, while tests
//!   supply in-process fakes that carry versions *and* published checksums.
//!   A checksum anchor can only ever come from the provider — never from the
//!   fetched bytes, which is what `updpkgsums` alone would happily accept.
//! * [`RecipeTransaction`] owns the snapshot/restore contract: the PKGBUILD
//!   bytes are snapshotted into a verified scratch directory *before the
//!   first write*, the pkgver+pkgrel+epoch rewrite lands on a staged copy and
//!   publishes as ONE tmp+mv, and every failure path restores byte-identical
//!   and reports [`RestoreStatus`] honestly (a failed restore is loud: the
//!   recipe "is left rewritten and must not be committed").
//! * [`sync_arch`] / [`sync_nvchecker`] are the two provider-family passes;
//!   each returns a [`SyncReport`] whose [`DispositionRow`]s the CLI renders
//!   with [`render_disposition`] as the run-level
//!   `Version and checksum sync this run (uncommitted — review with 'git
//!   diff', then commit):` block.
//!
//! The recipe's expanded `source=()` array is read the way `makepkg` reads it
//! — by sourcing the PKGBUILD in a `bash -c` child (the `pkgbuild_array_checked`
//! seam of the fish reference): tokenising the text gets `…{,.sig}` brace
//! pairs and `$pkgver` inside an entry wrong, and a mistake there silently
//! miscalculates checksum coverage. Evaluation failure is reported as
//! [`EvalError`], never masked as an empty array (the masking once let an
//! audit report a clean scan over recipes it never read, 2026-10-05).
//!
//! `--no-sync` is the caller's concern: the CLI simply never calls a pass.
//! When a pass is called, the caller has already established authorization —
//! for the nvchecker path that means the validated `version-sync=nvchecker`
//! topology tag; a `.nvchecker.toml` file alone NEVER authorizes a query or a
//! rewrite (`AGENTS.md` rule 18, 2026-10-01).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

// ---------------------------------------------------------------------------
// Version values and the one charset gate
// ---------------------------------------------------------------------------

/// Which PKGBUILD version field a value is destined for; the gate differs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VersionField {
    Pkgver,
    Pkgrel,
    Epoch,
}

/// The one charset gate every `pkgver`/`pkgrel`/`epoch` value must pass before
/// it becomes rewrite text or a PKGBUILD line. These values arrive from
/// OUTSIDE the tree (`pacman -Si` Version text, AUR and nvchecker metadata)
/// and `&`, `\` and `/` corrupt a rewrite rather than fail it — one gate, both
/// sync paths, no second spelling of the rule (2026-10-05; the nvchecker path
/// gated this charset long before the Arch path did).
pub fn version_value_ok(field: VersionField, value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    match field {
        VersionField::Pkgver | VersionField::Pkgrel => value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+')),
        VersionField::Epoch => value.chars().all(|c| c.is_ascii_digit()),
    }
}

/// The three fields a repo/provider version resolves to. Kept as validated
/// strings: they are written verbatim into a PKGBUILD, never re-formatted
/// through a numeric type that would drop `1.0`'s trailing zero.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionFields {
    pub epoch: String,
    pub pkgver: String,
    pub pkgrel: String,
}

impl VersionFields {
    /// `epoch:pkgver-pkgrel`, with the epoch prefix only when non-zero —
    /// makepkg's `get_full_version` shape (2026-10-06).
    pub fn render(&self) -> String {
        let core = format!("{}-{}", self.pkgver, self.pkgrel);
        if self.epoch == "0" {
            core
        } else {
            format!("{}:{}", self.epoch, core)
        }
    }

    /// Parse a repository `Version` string (`2.42.2-1`, `7.2.4-1.1`,
    /// `1:7.1-1`) exactly as the fish reference splits it: epoch is the
    /// `^[0-9]+:` prefix; pkgver runs to the first `-<digit>`; pkgrel is the
    /// rest, defaulting to `1` when absent.
    pub fn parse(full: &str) -> Option<VersionFields> {
        let (epoch, rest) = match full.find(':') {
            Some(i) if i > 0 && full[..i].chars().all(|c| c.is_ascii_digit()) => {
                (full[..i].to_string(), &full[i + 1..])
            }
            _ => ("0".to_string(), full),
        };
        let bytes = rest.as_bytes();
        let mut split = None;
        for (i, b) in bytes.iter().enumerate() {
            if *b == b'-' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit() {
                split = Some(i);
                break;
            }
        }
        let (pkgver, pkgrel) = match split {
            Some(i) => (rest[..i].to_string(), rest[i + 1..].to_string()),
            None => (rest.to_string(), "1".to_string()),
        };
        let pkgrel = if pkgrel.is_empty() {
            "1".to_string()
        } else {
            pkgrel
        };
        Some(VersionFields {
            epoch,
            pkgver,
            pkgrel,
        })
    }

    /// Every field must be writeable verbatim before a rewrite may start.
    pub fn validate(&self) -> bool {
        version_value_ok(VersionField::Pkgver, &self.pkgver)
            && version_value_ok(VersionField::Pkgrel, &self.pkgrel)
            && version_value_ok(VersionField::Epoch, &self.epoch)
    }
}

/// `vercmp` semantics: shell out to pacman-contrib's `vercmp` through `PATH`
/// and read its -1/0/1 answer; `None` means the tool is absent and callers
/// fall back to exact-string comparison (the fish reference's fallback).
/// The spawn is build-side (makepkg family) and goes through
/// [`gsa_model::privilege::build_command`] so it runs as the build user under
/// a privileged engine — 2026-10-16 sweep: it was the one makepkg-family
/// tool still spawned as root.
pub fn vercmp(a: &str, b: &str) -> Option<i32> {
    let out = gsa_model::privilege::build_command("vercmp")
        .arg(a)
        .arg(b)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.trim().parse::<i32>().ok()
}

// ---------------------------------------------------------------------------
// Source entries
// ---------------------------------------------------------------------------

/// VCS transport of a `proto+url` source entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VcsProtocol {
    Git,
    Svn,
    Hg,
    Bzr,
}

/// One expanded `source=()` entry, exactly as `makepkg` sees it. The `name::`
/// override matters: `udisks2::git+…` downloads to `udisks2`, and reading the
/// URL basename instead made the verifier look for a file that does not exist
/// (and, for util-linux's renamed LICENSE, find a *different* file sharing
/// the name — a false mismatch in one direction and a false pass in the
/// other).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceEntry(pub String);

impl SourceEntry {
    /// Wrap one raw expanded entry.
    pub fn new(raw: impl Into<String>) -> SourceEntry {
        SourceEntry(raw.into())
    }

    /// The URL part with any `name::` override removed; `None` for an in-tree
    /// file (patch, dotfile, `.install`) that is not a download at all.
    pub fn url(&self) -> Option<&str> {
        let e = match self.0.find("::") {
            Some(i) => &self.0[i + 2..],
            None => &self.0,
        };
        if e.contains("://") {
            Some(e)
        } else {
            None
        }
    }

    /// The VCS protocol, read from the URL part: `fish::git+https://…` is a
    /// git checkout, and testing the raw entry would misclassify it as a
    /// tarball and then refuse the build.
    pub fn vcs(&self) -> Option<VcsProtocol> {
        match crate::freshness::scheme_vcs(self.url()?)? {
            crate::VcsKind::Git => Some(VcsProtocol::Git),
            crate::VcsKind::Svn => Some(VcsProtocol::Svn),
            crate::VcsKind::Hg => Some(VcsProtocol::Hg),
            crate::VcsKind::Bzr => Some(VcsProtocol::Bzr),
        }
    }

    /// The name `makepkg` gives the entry — what a checksum array describes:
    /// the `name::` override when present, else the URL basename. `None` for
    /// a detached signature (`.sig`/`.asc`/`.signature`/`.sign` — makepkg
    /// writes `SKIP` for those; `.sign` is the kernel.org spelling that once
    /// made an official-SKIP entry look unanchorable and refused the recipe,
    /// 2026-09-24) and for an in-tree file.
    pub fn filename(&self) -> Option<String> {
        let name = if let Some(i) = self.0.find("::") {
            self.0[..i].to_string()
        } else {
            url_basename(self.url()?)?
        };
        if name.is_empty() || crate::freshness::is_signature_filename(&name) {
            return None;
        }
        Some(name)
    }

    /// The REMOTE basename of the URL — the GitHub release-asset binding key.
    /// For a `name::url` source the asset is selected by this name while
    /// `name` still identifies the local fetched file.
    pub fn remote_basename(&self) -> Option<String> {
        url_basename(self.url()?)
    }

    /// The pinned VCS ref of a `#tag=`/`#commit=` fragment, with makepkg's
    /// `?signed` verification suffix stripped (the ref name itself must never
    /// carry it, or `git archive` looks up a ref that cannot exist and the
    /// anchor reports a false checksum mismatch: systemd, 2026-10-02).
    pub fn vcs_ref(&self) -> Option<(String, String)> {
        let url = self.url()?;
        let frag = url.split_once('#')?.1;
        let frag = frag.strip_suffix("?signed").unwrap_or(frag);
        let (kind, value) = frag.split_once('=')?;
        match kind {
            "tag" | "commit" => Some((kind.to_string(), value.to_string())),
            _ => None,
        }
    }
}

/// makepkg's `get_filename` for a git source: the `SRCDEST` mirror directory
/// name and the `$srcdir` checkout name.
///
/// Two rules, and the difference between them is load-bearing: an explicit
/// `name::` prefix is returned **verbatim** (makepkg prints `${netfile%%::*}`
/// and stops), while a bare URL is reduced to its basename and THEN truncated
/// at the first `.git` (`${filename%%.git*}`). Truncating both spellings turns
/// `onlyoffice.github.io::git+…/onlyoffice.github.io` into `onlyoffice`, which
/// is not a directory that exists anywhere.
fn makepkg_git_name(entry: &SourceEntry) -> Option<String> {
    if let Some(i) = entry.0.find("::") {
        let name = &entry.0[..i];
        return if name.is_empty() {
            None
        } else {
            Some(name.to_string())
        };
    }
    let name = url_basename(entry.url()?)?;
    Some(match name.find(".git") {
        Some(i) => name[..i].to_string(),
        None => name,
    })
}

/// Every `SRCDEST` mirror this recipe's build will read, one `(source name,
/// mirror path)` pair per git source, deduped in declaration order.
///
/// This is the BUILD-side companion of the snapshot pass's own per-source
/// mirror resolution, and it exists so the build path asks the same question
/// the pass does: a recipe whose mirror directory is present but not a
/// repository cannot be built OR pinned, and makepkg's own words for it
/// (`'<mirror>' is not a clone of '<url>', or a silent `git clone` failure
/// inside `extract_git`) name the symptom without naming the fault.
///
/// The `source=()` array is the EVALUATED one — `pkgbuild_array_checked`,
/// which sources the recipe through `build_command` (dropped to the build
/// user) exactly as the snapshot pass does. A static scan would be the wrong
/// evidence: 439 of 670 recipes in the real tree build their `source` array
/// from variables, so a scan-only gate would guard a third of the roster and
/// silently skip the rest. Evaluating is not a new privilege for the build
/// path — makepkg is about to source this same PKGBUILD. An unreadable array
/// yields no entries (nothing to attribute), never a guessed mirror.
///
/// Only git sources are listed: makepkg keeps a bare mirror for git alone,
/// so probing an svn/hg checkout path would invent a directory that cannot
/// exist.
pub fn build_mirror_paths(recipe_dir: &Path, src_root: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = pkgbuild_array_checked(recipe_dir, "source") else {
        return Vec::new();
    };
    mirror_paths_of(&entries, src_root)
}

/// [`build_mirror_paths`] over already-read entries (the seam its unit test
/// drives, and what a caller holding the array reuses).
pub fn mirror_paths_of(entries: &[String], src_root: &Path) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    for raw in entries {
        let Some(name) = git_mirror_name(raw) else {
            continue;
        };
        if out.iter().any(|(n, _)| n == &name) {
            continue;
        }
        out.push((name.clone(), src_root.join(name)));
    }
    out
}

/// [`build_mirror_paths`] over the STATIC scan of `pkgbuild` content.
///
/// For callers that hold the source text and must not spawn a shell
/// (`-Md`'s roster pass reads every recipe in the set, where one `bash` per
/// recipe would dominate the run). It under-reports a shell-dynamic
/// `source=()` by design: a finding it never names is the same stand-down a
/// failed evaluation gives, and the doctor is a report, not a gate.
pub fn build_mirror_paths_of_pkgbuild(pkgbuild: &str, src_root: &Path) -> Vec<(String, PathBuf)> {
    let scan = crate::scan_pkgbuild(pkgbuild);
    let entries: Vec<String> = match scan.vars.get("source") {
        Some(crate::ScanValue::Array(items)) => items.clone(),
        Some(crate::ScanValue::Scalar(v)) => vec![v.clone()],
        None => Vec::new(),
    };
    mirror_paths_of(&entries, src_root)
}

/// The `SRCDEST` mirror name of ONE evaluated `source=()` entry, or `None`
/// when the entry is not a git checkout.
///
/// ONE derivation, shared by the build gate, `-Md`'s mirror rows and the
/// snapshot pass: a second copy of makepkg's naming rule drifts
/// (`AGENTS.md` §5 — the repo has paid for that class before).
pub fn git_mirror_name(raw: &str) -> Option<String> {
    let entry = SourceEntry::new(raw);
    if entry.vcs() != Some(VcsProtocol::Git) {
        return None;
    }
    non_empty(makepkg_git_name(&entry))
}

/// [`git_mirror_name`] over an already-classified source (a caller holding
/// `.SRCINFO`'s evaluated array, which is the authoritative spelling — never
/// a re-parse of the raw entry, which would have to un-split the `name::`
/// prefix the classifier already consumed).
pub fn git_mirror_name_of(source: &crate::ClassifiedSource) -> Option<String> {
    if source.kind != crate::SourceKind::Vcs(crate::VcsKind::Git) {
        return None;
    }
    match &source.name {
        // makepkg prints `${netfile%%::*}` and stops: the alias is verbatim.
        Some(name) => non_empty(Some(name.clone())),
        None => {
            let name = url_basename(&source.location)?;
            non_empty(Some(match name.find(".git") {
                Some(i) => name[..i].to_string(),
                None => name,
            }))
        }
    }
}

fn non_empty(name: Option<String>) -> Option<String> {
    name.filter(|n| !n.is_empty())
}

fn url_basename(url: &str) -> Option<String> {
    let stripped = match url.find(['?', '#']) {
        Some(i) => &url[..i],
        None => url,
    };
    // makepkg strips trailing slashes before deriving the checkout name (the
    // `url=`-ending-in-`/` libyuv shape left an empty basename and the VCS
    // recorder refused a green build with 'missing local checkout').
    let stripped = stripped.trim_end_matches('/');
    let name = stripped.rsplit('/').next().unwrap_or("");
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

// ---------------------------------------------------------------------------
// Isolated recipe evaluation (bash through PATH)
// ---------------------------------------------------------------------------

/// How an isolated recipe evaluation failed. Evaluation failure is a named
/// outcome, never an empty array (2026-10-05).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EvalError {
    /// `bash` is not on PATH — nothing can be evaluated.
    ToolMissing,
    /// The recipe could not be sourced (`bash -c` rc 2).
    NotSourcable,
    /// The requested name is not a valid shell identifier.
    InvalidName,
}

impl std::fmt::Display for EvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EvalError::ToolMissing => write!(f, "bash is not available on PATH"),
            EvalError::NotSourcable => write!(f, "the PKGBUILD could not be sourced"),
            EvalError::InvalidName => write!(f, "invalid variable/array name"),
        }
    }
}

/// `pkgbuild_var` semantics: the evaluated value of one PKGBUILD scalar (an
/// unset variable is the empty string). Positional arguments only — a recipe
/// path may carry a quote the interpolated form would break or inject
/// through (2026-10-05).
pub fn pkgbuild_var(recipe_dir: &Path, var: &str) -> Result<String, EvalError> {
    if !valid_name(var) {
        return Err(EvalError::InvalidName);
    }
    let out = bash_eval(PKG_BUILD_VAR_SCRIPT, &[recipe_dir, Path::new(var)])?;
    match out.status.code() {
        Some(0) => Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .next()
            .unwrap_or("")
            .to_string()),
        _ => Err(EvalError::NotSourcable),
    }
}

/// `pkgbuild_array_checked` semantics: an expanded PKGBUILD array, one element
/// per line. Sourcing is the only way to get what `makepkg` sees —
/// `source=(…tar.gz{,.sig})` is two entries and `{,-doc}` is two more, and a
/// `$pkgver` inside an entry is a version. rc 0 with zero rows is a genuinely
/// empty array; a sourcing failure is [`EvalError::NotSourcable`], never
/// silently "no sources".
pub fn pkgbuild_array_checked(recipe_dir: &Path, name: &str) -> Result<Vec<String>, EvalError> {
    if !valid_name(name) {
        return Err(EvalError::InvalidName);
    }
    let out = bash_eval(PKG_BUILD_ARRAY_SCRIPT, &[recipe_dir, Path::new(name)])?;
    match out.status.code() {
        Some(0) => Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| l.to_string())
            .collect()),
        _ => Err(EvalError::NotSourcable),
    }
}

fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn bash_eval(script: &str, args: &[&Path]) -> Result<std::process::Output, EvalError> {
    // Build-domain command: `script` evaluates recipe code (arbitrary shell
    // from the PKGBUILD), so under a privileged run it is dropped to the
    // build user — a recipe never executes as root.
    let mut cmd = gsa_model::privilege::build_command("bash");
    cmd.arg("-c").arg(script).arg("_");
    for a in args {
        cmd.arg(a);
    }
    cmd.output().map_err(|_| EvalError::ToolMissing)
}

const PKG_BUILD_VAR_SCRIPT: &str = r#"
[[ $2 =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]] || exit 2
__gsa_pkgbuild_var_name=$2
readonly __gsa_pkgbuild_var_name
cd "$1" || exit 1
source ./PKGBUILD >/dev/null 2>&1 || exit $?
declare -p "$__gsa_pkgbuild_var_name" >/dev/null 2>&1 || exit 0
printf "%s\n" "${!__gsa_pkgbuild_var_name}"
"#;

const PKG_BUILD_ARRAY_SCRIPT: &str = r#"
[[ $2 =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]] || exit 2
__gsa_arr_name=$2
cd "$1" || exit 2
source ./PKGBUILD >/dev/null 2>&1 || exit 2
declare -p "$__gsa_arr_name" >/dev/null 2>&1 || exit 0
eval "set -- \"\${$__gsa_arr_name[@]}\""
(( $# )) || exit 0
printf "%s\n" "$@"
"#;

/// Plan the bump of a COMPUTED `pkgver` (`pkgver=${_major}.${_rcver}`): one
/// `var=newvalue` row per variable assignment that must move for the
/// expression to evaluate to TARGET, chosen by keeping the most variables
/// unchanged and then the smallest total edit distance to their current
/// values (a plain rc bump moves only `_rcver`). The expression itself is
/// never rewritten — clobbering it with a literal silently pins the version
/// and defeats the variable tracking (the `pkgver()`-override hazard in
/// reverse). Ported verbatim from the fish reference's bash planner; the
/// tokenizer refuses anything beyond `$var`/`${var}` rather than guessing.
/// Exit: 0 planned · 2 unsupported expression · 3 unrewritable variable ·
/// 4 target not expressible through the expression.
const PKG_BUILD_PLAN_SCRIPT: &str = r##"
pkg_path=$1
target=$2
rhs=""
while IFS= read -r line; do
    case "$line" in
        pkgver=*) rhs=${line#pkgver=}; break ;;
    esac
done <"$pkg_path/PKGBUILD"
[[ -n $rhs ]] || exit 2
case "$rhs" in
    \"*\") rhs=${rhs#\"}; rhs=${rhs%\"} ;;
esac

segs=()
seg_vars=()
lit=""
i=0
len=${#rhs}
while ((i < len)); do
    ch=${rhs:i:1}
    if [[ $ch == "$" ]]; then
        j=$((i + 1))
        if ((j < len)) && [[ ${rhs:j:1} == "{" ]]; then
            j=$((j + 1))
            name=""
            while ((j < len)) && [[ ${rhs:j:1} == [A-Za-z0-9_] ]]; do
                name+=${rhs:j:1}
                j=$((j + 1))
            done
            if [[ -z $name || ${rhs:j:1} != "}" ]]; then exit 2; fi
            end=$((j + 1))
        else
            name=""
            while ((j < len)) && [[ ${rhs:j:1} == [A-Za-z0-9_] ]]; do
                name+=${rhs:j:1}
                j=$((j + 1))
            done
            [[ -n $name ]] || exit 2
            end=$j
        fi
        [[ $name == [A-Za-z_]* ]] || exit 2
        case "$name" in pkgver | pkgrel | epoch) exit 2 ;; esac
        if [[ -n $lit ]]; then segs+=("L$lit"); lit=""; fi
        segs+=("V$name")
        seg_vars+=("$name")
        i=$end
    elif [[ $ch == "\`" ]]; then
        exit 2
    else
        lit+=$ch
        i=$((i + 1))
    fi
done
[[ -n $lit ]] && segs+=("L$lit")
has_var=0
for s in "${segs[@]}"; do [[ $s == V* ]] && has_var=1; done
((has_var)) || exit 2

cd "$pkg_path" || exit 2
source ./PKGBUILD >/dev/null 2>&1 || exit 2
declare -A cur=()
var_order=()
for name in "${seg_vars[@]}"; do
    [[ -z ${cur[$name]+x} ]] || continue
    var_order+=("$name")
    eval "cur[\$name]=\${$name-}"
    [[ $(grep -c "^$name=" PKGBUILD) == 1 ]] || exit 3
    assign=$(grep -m1 "^$name=" PKGBUILD)
    val=${assign#*=}
    case "$val" in
        \"*\") val=${val#\"}; val=${val%\"} ;;
    esac
    [[ $val =~ ^[A-Za-z0-9._+-]*$ ]] || exit 3
done

sep=$(printf "\037")
declare -a sols=()
solve() {
    local idx=$1 pos=$2 prefix=$3
    local tlen=${#target}
    if ((idx == ${#segs[@]})); then
        ((pos == tlen)) && sols+=("$prefix")
        return 0
    fi
    local seg=${segs[idx]}
    if [[ $seg == L* ]]; then
        local text=${seg#L}
        [[ ${target:pos:${#text}} == "$text" ]] || return 0
        solve $((idx + 1)) $((pos + ${#text})) "$prefix"
        return 0
    fi
    local nextlit=""
    if ((idx + 1 < ${#segs[@]})) && [[ ${segs[idx+1]} == L* ]]; then
        nextlit=${segs[idx+1]#L}
    fi
    if [[ -z $nextlit ]]; then
        if ((idx + 1 == ${#segs[@]})); then
            ((pos < tlen)) || return 0
            solve $((idx + 1)) $tlen "$prefix$sep${target:pos}"
        else
            local k
            for ((k = pos + 1; k <= tlen; k++)); do
                solve $((idx + 1)) $k "$prefix$sep${target:pos:k-pos}"
            done
        fi
        return 0
    fi
    local nl=${#nextlit} o
    for ((o = 1; pos + o + nl <= tlen; o++)); do
        [[ ${target:pos+o:nl} == "$nextlit" ]] || continue
        solve $((idx + 1)) $((pos + o)) "$prefix$sep${target:pos:o}"
    done
}
solve 0 0 ""
((${#sols[@]})) || exit 4

lev() {
    local a=$1 b=$2 i j
    local -a prev currow
    for ((j = 0; j <= ${#b}; j++)); do prev[j]=$j; done
    for ((i = 1; i <= ${#a}; i++)); do
        currow[0]=$i
        for ((j = 1; j <= ${#b}; j++)); do
            local cost=1
            [[ ${a:i-1:1} == "${b:j-1:1}" ]] && cost=0
            local m=$((prev[j] + 1))
            ((currow[j-1] + 1 < m)) && m=$((currow[j-1] + 1))
            ((prev[j] + cost < m)) && m=$((prev[j] + cost))
            currow[j]=$m
        done
        for ((j = 0; j <= ${#b}; j++)); do prev[j]=${currow[j]}; done
    done
    printf "%s\n" "${prev[${#b}]}"
}

declare -A best=()
have_best=0
best_unchanged=-1
best_dist=1000000
for sol in "${sols[@]}"; do
    body=${sol#"$sep"}
    IFS=$sep read -r -a vals <<<"$body"
    ((${#vals[@]} == ${#seg_vars[@]})) || continue
    declare -A newval=()
    ok=1
    for ((k = 0; k < ${#seg_vars[@]}; k++)); do
        name=${seg_vars[k]}
        v=${vals[k]}
        if [[ -n ${newval[$name]+x} && ${newval[$name]} != "$v" ]]; then ok=0; break; fi
        newval[$name]=$v
    done
    ((ok)) || continue
    unchanged=0
    dist=0
    for name in "${var_order[@]}"; do
        if [[ ${cur[$name]} == "${newval[$name]}" ]]; then
            unchanged=$((unchanged + 1))
        else
            d=$(lev "${cur[$name]}" "${newval[$name]}")
            dist=$((dist + d))
        fi
    done
    if ((unchanged > best_unchanged)) || { ((unchanged == best_unchanged)) && ((dist < best_dist)); }; then
        have_best=1
        best_unchanged=$unchanged
        best_dist=$dist
        best=()
        for name in "${var_order[@]}"; do best[$name]=${newval[$name]}; done
    fi
done
((have_best)) || exit 4

for name in "${var_order[@]}"; do
    [[ ${cur[$name]} == "${best[$name]}" ]] && continue
    printf "%s=%s\n" "$name" "${best[$name]}"
done
exit 0
"##;

pub fn pkgbuild_pkgver_rhs_checked(recipe_dir: &Path) -> std::io::Result<Option<String>> {
    let text = fs::read_to_string(recipe_dir.join("PKGBUILD"))?;
    for line in text.lines() {
        if let Some(rhs) = line.strip_prefix("pkgver=") {
            return Ok(Some(rhs.to_string()));
        }
    }
    Ok(None)
}

/// Raw text of the first top-level `pkgver=` assignment, unevaluated. `None`
/// when the recipe has no such line (a `pkgver()` function, which the sync
/// paths skip — inserting a literal would OVERRIDE `pkgver()` and pin the
/// version, defeating dev-branch tracking).
pub fn pkgbuild_pkgver_rhs(recipe_dir: &Path) -> Option<String> {
    pkgbuild_pkgver_rhs_checked(recipe_dir).ok().flatten()
}

// ---------------------------------------------------------------------------
// Scratch space and the recipe transaction
// ---------------------------------------------------------------------------

/// A structural failure of the sync machinery itself (scratch, snapshot,
/// staged publish). Policy refusals are typed outcomes, not errors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncError {
    /// What structurally failed.
    pub message: String,
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for SyncError {}

fn sync_err(message: impl Into<String>) -> SyncError {
    SyncError {
        message: message.into(),
    }
}

/// A verified scratch directory outside the repository. Deriving paths from
/// an UNCHECKED temp dir collapses them to the filesystem root on failure
/// ("/PKGBUILD.orig"), where a root-mode failure path would "restore" from
/// `/PKGBUILD.orig` (2026-10-05). Every path a transaction uses derives only
/// from the directory this returns, and a `$TMPDIR` inside the repository is
/// refused outright — scratch must never be committed by accident.
pub struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    /// Create `gsa-<label>.<unique>` under `$TMPDIR` (or the system temp
    /// dir), refusing a base that resolves inside `repo_root`.
    pub fn new(label: &str, repo_root: &Path) -> Result<ScratchDir, SyncError> {
        let repo = fs::canonicalize(repo_root)
            .map_err(|_| sync_err("cannot resolve the repository root"))?;
        let base = match std::env::var_os("TMPDIR") {
            Some(v) if !v.is_empty() => PathBuf::from(v),
            _ => std::env::temp_dir(),
        };
        let base = fs::canonicalize(&base)
            .map_err(|_| sync_err("cannot resolve a safe temporary directory"))?;
        if base == repo || base.starts_with(&repo) {
            return Err(sync_err("TMPDIR must be outside the repository"));
        }
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = base.join(format!("gsa-{}.{}.{}", label, std::process::id(), nanos));
        fs::create_dir(&dir)
            .map_err(|_| sync_err("cannot create an isolated temporary directory"))?;
        let resolved = match fs::canonicalize(&dir) {
            Ok(p) => p,
            Err(_) => {
                let _ = fs::remove_dir_all(&dir);
                return Err(sync_err("cannot resolve the isolated temporary directory"));
            }
        };
        Ok(ScratchDir { path: resolved })
    }

    /// The verified scratch root.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// What a restore attempt actually achieved — never a claim. A recipe left
/// rewritten after a failed restore is exactly what the owner must be told
/// about ("left rewritten and must not be committed", 2026-10-05).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestoreStatus {
    /// The snapshot was republished over the recipe byte-identically.
    Restored,
    /// Nothing had reached the tracked file yet, so there was nothing to
    /// restore — the recipe still holds its pre-pass bytes.
    NothingToRestore,
    /// The restore FAILED; the recipe is left rewritten and must not be
    /// committed.
    Failed(String),
}

impl RestoreStatus {
    /// Did the recipe end up in its pre-pass state?
    pub fn ok(&self) -> bool {
        matches!(
            self,
            RestoreStatus::Restored | RestoreStatus::NothingToRestore
        )
    }
}

/// The staged filename of a rewrite. Fixed per process so a test can predict
/// it (and pre-create it to force a publish failure); the per-process name
/// cannot collide with a concurrent run's (2026-10-05).
pub fn staged_name() -> String {
    format!("PKGBUILD.tmp.{}", std::process::id())
}

/// Sweep the staging litter this module's own writers leave behind when a
/// run crashes mid-write: the staged copy, `write_atomic`'s sibling temps,
/// the restore work copy (`PKGBUILD.tmp.*`) and the `.SRCINFO` refresh temp
/// (`.SRCINFO.tmp.*`). Exact prefixes with a non-empty suffix only — the
/// tracked `PKGBUILD`/`.SRCINFO`, a near-miss name (`PKGBUILD.tmp`), and
/// anything merely sharing a prefix (a directory squatting on the staged
/// name) can never match; only regular files directly inside the recipe dir
/// are touched. Best-effort: litter cleanup must never block a sync. Runs at
/// transaction begin, BEFORE this transaction writes anything, so the
/// in-process `restore()` work copy cannot be caught mid-use — and a dead
/// run's `*.restore` snapshot is swept like the rest (same prefix, same
/// crash origin).
fn sweep_staging_litter(recipe_dir: &Path) {
    let Ok(entries) = fs::read_dir(recipe_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let ours = ["PKGBUILD.tmp.", ".SRCINFO.tmp."]
            .iter()
            .any(|p| name.strip_prefix(p).is_some_and(|rest| !rest.is_empty()));
        if !ours {
            continue;
        }
        if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Owns the snapshot → staged write → one tmp+mv publish → restore lifecycle
/// of one recipe rewrite. The snapshot is taken BEFORE the first write; every
/// failure path of every pass funnels through [`RecipeTransaction::restore`],
/// which publishes the snapshot through its own tmp+mv (a reader never sees a
/// half-copied recipe). The tracked PKGBUILD is never edited in place — even
/// `updpkgsums`, an external in-place writer, only ever receives a staged
/// copy whose result comes back through the same one tmp+mv publish.
pub struct RecipeTransaction {
    recipe_dir: PathBuf,
    _scratch: ScratchDir,
    snapshot: PathBuf,
    staged: PathBuf,
    dirty: bool,
}

impl RecipeTransaction {
    /// Snapshot `<recipe_dir>/PKGBUILD` into verified scratch outside the
    /// repository. Fails closed: without a rollback-safe snapshot the version
    /// sync must not start at all.
    pub fn begin(recipe_dir: &Path, repo_root: &Path) -> Result<RecipeTransaction, SyncError> {
        // Sweep a previous crashed run's debris before this transaction can
        // add any of its own.
        sweep_staging_litter(recipe_dir);
        let scratch = ScratchDir::new("version-sync", repo_root)?;
        let snapshot = scratch.path().join("PKGBUILD.original");
        if fs::copy(recipe_dir.join("PKGBUILD"), &snapshot).is_err() {
            return Err(sync_err("cannot snapshot PKGBUILD before the version sync"));
        }
        let staged = recipe_dir.join(staged_name());
        Ok(RecipeTransaction {
            recipe_dir: recipe_dir.to_path_buf(),
            _scratch: scratch,
            snapshot,
            staged,
            dirty: false,
        })
    }

    /// The staged copy every field rewrite writes to (permissions preserved).
    pub fn stage(&self) -> Result<PathBuf, SyncError> {
        fs::copy(self.recipe_dir.join("PKGBUILD"), &self.staged)
            .map_err(|_| sync_err("could not stage the version rewrite"))?;
        // The staged copy is the build user's work file: `updpkgsums` (makepkg
        // family, dropped to the build user) rewrites it in place, so a
        // root-owned copy is unwritable for it — the second half of the
        // 2026-10-17 store privilege bug (the first half was the store's own
        // directory ownership).
        gsa_model::privilege::own_to_build_user(&self.staged).map_err(|e| {
            sync_err(&format!(
                "could not hand the staged rewrite to the build user: {e}"
            ))
        })?;
        Ok(self.staged.clone())
    }

    /// Publish the whole pkgver+pkgrel+epoch rewrite as ONE tmp+mv, so no
    /// reader and no second run can observe the recipe between two of its own
    /// fields.
    pub fn publish(&mut self) -> Result<(), SyncError> {
        // fsync before the rename — the staged bytes may come from an
        // external writer (`updpkgsums`) that never synced them itself, and a
        // rename over unsynced data is the half-published recipe this path
        // exists to prevent (`write_atomic`'s standard).
        if let Err(e) = fs::File::open(&self.staged).and_then(|f| f.sync_all()) {
            return Err(sync_err(format!("could not flush the staged rewrite: {e}")));
        }
        fs::rename(&self.staged, self.recipe_dir.join("PKGBUILD"))
            .map_err(|_| sync_err("could not publish the version rewrite"))?;
        gsa_model::privilege::own_to_build_user(&self.recipe_dir.join("PKGBUILD")).map_err(
            |e| {
                sync_err(format!(
                    "could not hand the published recipe back to the build user: {e}"
                ))
            },
        )?;
        self.dirty = true;
        Ok(())
    }

    /// Drop an unpublished staged copy on an abort.
    pub fn discard_staged(&self) {
        let _ = fs::remove_file(&self.staged);
    }

    /// Restore the pre-pass bytes: copy the snapshot to a fresh staged name
    /// and rename it over the recipe. The status is measured, not claimed.
    pub fn restore(&mut self) -> RestoreStatus {
        // Any staged copy is unpublished by definition — the tracked file is
        // about to be republished from the snapshot — so it must not survive
        // the abort as litter.
        self.discard_staged();
        if !self.dirty {
            return RestoreStatus::NothingToRestore;
        }
        let work = self.recipe_dir.join(format!("{}.restore", staged_name()));
        if let Err(e) = fs::copy(&self.snapshot, &work) {
            return RestoreStatus::Failed(format!("could not copy the snapshot back: {e}"));
        }
        if let Err(e) = fs::rename(&work, self.recipe_dir.join("PKGBUILD")) {
            let _ = fs::remove_file(&work);
            return RestoreStatus::Failed(format!("could not republish the snapshot: {e}"));
        }
        if let Err(e) = gsa_model::privilege::own_to_build_user(&self.recipe_dir.join("PKGBUILD")) {
            return RestoreStatus::Failed(format!(
                "restored the recipe but could not hand it back to the build user: {e}"
            ));
        }
        self.dirty = false;
        RestoreStatus::Restored
    }

    /// Success path: leave the rewritten recipe in the working tree,
    /// UNCOMMITTED — a run never commits; that disposition stays the
    /// maintainer's.
    pub fn keep(self) {}
}

/// Why a pkgver rewrite could not be applied — the named refusal classes of
/// the fish reference (rc 3/4/5 there), preserved as types instead of being
/// collapsed into one code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PkgverPlanError {
    /// The value itself cannot be written verbatim (`&`, `\`, `/`, whitespace).
    UnsafeValue,
    /// `pkgver` is computed by an expression this sync cannot rewrite (only
    /// literal-and-`${var}` constructions are); bump its variables by hand.
    UnsupportedExpression,
    /// Upstream version cannot be expressed through the recipe's pkgver
    /// expression; the recipe keeps its current version.
    Inexpressible,
    /// A referenced variable has no single plain-literal assignment line to
    /// rewrite; bump it by hand.
    UnrewritableVariable,
    /// The write itself failed; the caller owns restore semantics.
    WriteFailed,
}

impl std::fmt::Display for PkgverPlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PkgverPlanError::UnsafeValue => {
                write!(f, "unsupported version format for a safe rewrite")
            }
            PkgverPlanError::UnsupportedExpression => write!(
                f,
                "pkgver is computed by an expression this version sync cannot rewrite (only literal-and-${{var}} constructions are); bump its variables by hand"
            ),
            PkgverPlanError::Inexpressible => write!(
                f,
                "upstream version cannot be expressed through this recipe's pkgver expression; the recipe keeps its current version"
            ),
            PkgverPlanError::UnrewritableVariable => write!(
                f,
                "a pkgver variable has no single plain-literal assignment line to rewrite; bump it by hand"
            ),
            PkgverPlanError::WriteFailed => write!(f, "the staged write failed"),
        }
    }
}

/// Rewrite `pkgver` on the caller's STAGED copy. A literal `pkgver=` line is
/// rewritten as it always was; a COMPUTED `pkgver=${var}…` expression is
/// never clobbered with a literal — its variables are bumped instead so it
/// evaluates to `new_pkgver`.
pub fn apply_pkgver_version(
    staged: &Path,
    recipe_dir: &Path,
    new_pkgver: &str,
) -> Result<(), PkgverPlanError> {
    if !version_value_ok(VersionField::Pkgver, new_pkgver) {
        return Err(PkgverPlanError::UnsafeValue);
    }
    let text = fs::read_to_string(staged).map_err(|_| PkgverPlanError::WriteFailed)?;
    let rhs = match text.lines().find_map(|l| l.strip_prefix("pkgver=")) {
        Some(r) => r.to_string(),
        None => return Err(PkgverPlanError::UnsupportedExpression),
    };
    // Computed iff bash would expand it: anything outside a single-quoted RHS
    // that carries `$` or a command substitution.
    let quoted = rhs.len() >= 2 && rhs.starts_with('\'') && rhs.ends_with('\'');
    let computed = !quoted && (rhs.contains('$') || rhs.contains('`'));

    if !computed {
        let rewritten = rewrite_lines(&text, "pkgver=", &format!("pkgver={new_pkgver}"));
        write_atomic(staged, &rewritten).map_err(|_| PkgverPlanError::WriteFailed)?;
        return Ok(());
    }

    // Computed: touch nothing unless the version must actually move.
    let cur =
        pkgbuild_var(recipe_dir, "pkgver").map_err(|_| PkgverPlanError::UnsupportedExpression)?;
    if cur == new_pkgver {
        return Ok(());
    }
    let plan = pkgbuild_pkgver_plan(recipe_dir, new_pkgver)?;
    for row in plan {
        let Some((name, value)) = row.split_once('=') else {
            return Err(PkgverPlanError::UnsupportedExpression);
        };
        if !valid_name(name) {
            return Err(PkgverPlanError::UnsupportedExpression);
        }
        if !version_value_ok(VersionField::Pkgver, value) {
            return Err(PkgverPlanError::UnsupportedExpression);
        }
        let current = fs::read_to_string(staged).map_err(|_| PkgverPlanError::WriteFailed)?;
        let rewritten = rewrite_lines(&current, &format!("{name}="), &format!("{name}={value}"));
        write_atomic(staged, &rewritten).map_err(|_| PkgverPlanError::WriteFailed)?;
    }
    Ok(())
}

/// Plan a computed-pkgver bump: `var=value` rows only. Exit mapping mirrors
/// the bash planner.
fn pkgbuild_pkgver_plan(recipe_dir: &Path, target: &str) -> Result<Vec<String>, PkgverPlanError> {
    let out = bash_eval(PKG_BUILD_PLAN_SCRIPT, &[recipe_dir, Path::new(target)])
        .map_err(|_| PkgverPlanError::WriteFailed)?;
    match out.status.code() {
        Some(0) => Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| l.to_string())
            .collect()),
        Some(3) => Err(PkgverPlanError::UnrewritableVariable),
        Some(4) => Err(PkgverPlanError::Inexpressible),
        _ => Err(PkgverPlanError::UnsupportedExpression),
    }
}

/// The pkgrel/epoch half of a version rewrite, applied to the caller's staged
/// PKGBUILD. `pkgrel` is always rewritten; `epoch` is rewritten when present
/// and inserted after the `pkgrel` line only when non-zero (never inside
/// `pkgver` — makepkg rejects colons there).
pub fn apply_release_metadata(
    staged: &Path,
    pkgrel: &str,
    epoch: &str,
) -> Result<(), PkgverPlanError> {
    if !version_value_ok(VersionField::Pkgrel, pkgrel)
        || !version_value_ok(VersionField::Epoch, epoch)
    {
        return Err(PkgverPlanError::UnsafeValue);
    }
    let text = fs::read_to_string(staged).map_err(|_| PkgverPlanError::WriteFailed)?;
    let has_epoch = text.lines().any(|l| l.starts_with("epoch="));
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        if line.starts_with("pkgrel=") {
            out.push(format!("pkgrel={pkgrel}"));
            if !has_epoch && epoch != "0" {
                out.push(format!("epoch={epoch}"));
            }
        } else if has_epoch && line.starts_with("epoch=") {
            out.push(format!("epoch={epoch}"));
        } else {
            out.push(line.to_string());
        }
    }
    let joined = join_lines(&out, text.ends_with('\n'));
    write_atomic(staged, &joined).map_err(|_| PkgverPlanError::WriteFailed)
}

fn rewrite_lines(text: &str, prefix: &str, replacement: &str) -> String {
    let out: Vec<String> = text
        .lines()
        .map(|l| {
            if l.starts_with(prefix) {
                replacement.to_string()
            } else {
                l.to_string()
            }
        })
        .collect();
    join_lines(&out, text.ends_with('\n'))
}

fn join_lines(lines: &[String], trailing_newline: bool) -> String {
    let mut s = lines.join("\n");
    if trailing_newline {
        s.push('\n');
    }
    s
}

/// Write `content` and publish it atomically: a sibling temp file, fsynced,
/// then renamed over the target. (The 2026-10-17 sweep found this creating
/// the file in place despite the name — a crash could leave a half-written
/// staged copy.)
fn write_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    let mut tmp_name = path.as_os_str().to_owned();
    tmp_name.push(format!(".tmp.{}", std::process::id()));
    let tmp = std::path::PathBuf::from(tmp_name);
    let result = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
        // Recipe files are the build user's working data (canonical store or
        // dev checkout); a root-created temp renamed over one must not
        // re-root the file the build user's tools rewrite next.
        gsa_model::privilege::own_to_build_user(&tmp).map_err(std::io::Error::other)?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

// ---------------------------------------------------------------------------
// Committed .SRCINFO refresh
// ---------------------------------------------------------------------------

/// What refreshing the committed `.SRCINFO` achieved. A failure is surfaced
/// twice on purpose: a named line carrying the regeneration command and the
/// run-level witness — the stale committed `.SRCINFO` stays the truth later
/// gates read until the owner regenerates it (2026-10-05).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SrcinfoRefresh {
    /// Regenerated and republished (or never needed).
    Refreshed,
    /// No committed `.SRCINFO` to refresh (nothing to do).
    NonePresent,
    /// `makepkg --printsrcinfo` failed.
    MakepkgFailed(String),
    /// The refreshed file could not replace the committed one.
    PublishFailed(String),
}

impl SrcinfoRefresh {
    /// Did the refresh leave the committed `.SRCINFO` stale?
    pub fn failed(&self) -> bool {
        !matches!(
            self,
            SrcinfoRefresh::Refreshed | SrcinfoRefresh::NonePresent
        )
    }

    /// The witness suffix the fish sync line carries on failure — the gap
    /// rides the same line, where the run summary cannot bury it.
    pub fn witness_suffix(&self) -> &'static str {
        match self {
            SrcinfoRefresh::Refreshed | SrcinfoRefresh::NonePresent => "",
            _ => " — the committed .SRCINFO could NOT be refreshed; regenerate it with 'makepkg --printsrcinfo' before committing",
        }
    }
}

/// Regenerate the committed `.SRCINFO` through `makepkg` (PATH) and publish it
/// atomically. `updpkgsums` and this step run as the build user even in root
/// mode — `makepkg` refuses to run as root; `gsa-model::priv` drops the spawn
/// and hands the published file back to the build user.
pub fn refresh_package_srcinfo(recipe_dir: &Path) -> SrcinfoRefresh {
    let committed = recipe_dir.join(".SRCINFO");
    if !committed.is_file() {
        return SrcinfoRefresh::NonePresent;
    }
    let out = match gsa_model::privilege::build_command("makepkg")
        .arg("--printsrcinfo")
        .arg("--dir")
        .arg(recipe_dir)
        .env("GIT_CONFIG_COUNT", "0")
        .output()
    {
        Ok(o) => o,
        Err(e) => return SrcinfoRefresh::MakepkgFailed(format!("{e}")),
    };
    if !out.status.success() {
        return SrcinfoRefresh::MakepkgFailed(format!(
            "makepkg --printsrcinfo exited {}",
            out.status
        ));
    }
    let tmp = recipe_dir.join(format!(".SRCINFO.tmp.{}", std::process::id()));
    // fsync before the rename — `write_atomic`'s standard — so a crash
    // cannot leave the committed .SRCINFO renamed over unwritten bytes.
    let staged = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(&out.stdout)?;
        f.sync_all()
    })();
    if staged.is_err() {
        let _ = fs::remove_file(&tmp);
        return SrcinfoRefresh::PublishFailed("could not stage the refreshed .SRCINFO".into());
    }
    if fs::rename(&tmp, &committed).is_err() {
        let _ = fs::remove_file(&tmp);
        return SrcinfoRefresh::PublishFailed("could not replace the committed .SRCINFO".into());
    }
    if let Err(e) = gsa_model::privilege::own_to_build_user(&committed) {
        return SrcinfoRefresh::PublishFailed(format!(
            "refreshed the .SRCINFO but could not hand it back to the build user: {e}"
        ));
    }
    SrcinfoRefresh::Refreshed
}

// ---------------------------------------------------------------------------
// Provider seam
// ---------------------------------------------------------------------------

/// A provider failure. The pass maps these: outages and metadata races DEFER
/// (restore, retry later, never invent a version); unsupported mappings
/// refuse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderError {
    /// Network/tool outage or an AUR metadata race — retryable.
    Outage(String),
    /// The provider cannot express this recipe's version mapping.
    Unsupported(String),
    /// Metadata exists but disagrees or cannot be parsed.
    Invalid(String),
    /// A required PATH tool is missing.
    ToolMissing(String),
}

impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProviderError::Outage(m) => write!(f, "provider outage: {m}"),
            ProviderError::Unsupported(m) => write!(f, "unsupported mapping: {m}"),
            ProviderError::Invalid(m) => write!(f, "invalid metadata: {m}"),
            ProviderError::ToolMissing(m) => write!(f, "missing tool: {m}"),
        }
    }
}

/// The three answers a candidate-name query can give. "The name is unknown"
/// (pacman's not-found answer) and "the QUERY failed" (unsynced db, broken
/// mirror) are different claims: the first leaves nothing to sync to, the
/// second leaves the committed version's freshness UNVERIFIED and must never
/// fold into the first — that silent fold is what let a stale version build
/// with no log and no note (2026-10-05).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VersionAnswer {
    /// A full epoch/pkgver/pkgrel answer.
    Found(VersionFields),
    /// The name is not in the repos at all.
    UnknownName,
    /// The query itself failed.
    QueryFailed(String),
}

/// Provider-supplied release metadata (pkgrel/epoch) for a resolved pkgver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseMetadata {
    /// The upstream/local pkgrel to adopt under the family's policy.
    pub pkgrel: String,
    /// The epoch to adopt under the family's policy.
    pub epoch: String,
}

/// A provider-published checksum: the only values a refreshed sum may be
/// anchored to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedSum {
    /// `sha256`/`sha512`/`md5`/`b2`.
    pub algorithm: String,
    /// The published digest (lowercase hex).
    pub value: String,
}

/// The published checksums of one provider revision, keyed by the provider's
/// own binding (Arch/AUR: the name `makepkg` gives the source; GitHub: the
/// release-asset remote basename). `extras` are provider-only sources —
/// reported in the log, never anchored (2026-10-07 gcc-snapshot: AUR carries
/// `gcc-ada-repro.patch` for the ada frontend that recipe trims; byte
/// equality refused a checksum anchor that was correct for every source the
/// recipe does build).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PublishedSums {
    /// Binding key → published digest.
    pub entries: BTreeMap<String, PublishedSum>,
    /// Provider-only sources (never anchored).
    pub extras: Vec<String>,
    /// The identity whose revision carries these sums ("bash", an AUR
    /// pkgbase, a GitHub repo) — the anchor label names it.
    pub published_id: String,
}

/// One-way source coverage: every recipe source must appear VERBATIM in the
/// provider's list; a provider superset is valid (its extras are reported),
/// a recipe superset refuses the anchor (2026-10-09 gcc-snapshot: local fixes
/// on an anchored recipe live inside `prepare()`, never in `source=()`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Coverage {
    /// The provider covers every recipe source; extras are provider-only.
    Covered {
        /// Provider-only source entries.
        extras: Vec<String>,
    },
    /// The recipe ships sources the provider does not publish.
    NotCovered {
        /// Recipe sources missing from the provider list.
        missing: Vec<String>,
    },
}

/// Provider family — drives the release-metadata policy of the nvchecker
/// path (GitHub resets `pkgrel` to 1 only when `pkgver` moves; AUR takes
/// `pkgrel`/`epoch` from its `.SRCINFO`; anything else keeps the local
/// revision).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderFamily {
    /// The Arch official repos.
    Arch,
    /// The AUR.
    Aur,
    /// GitHub releases.
    Github,
    /// Any other nvchecker source.
    Other,
}

/// The injection seam tests replace with fakes and production fills with
/// PATH-shelling handles. Everything a checksum anchor needs — the published
/// values AND the binding from source entry to map key — comes through this
/// trait, so a substituted download can never become the anchor.
pub trait VersionProvider {
    /// Disposition-row label: "Arch repo", "AUR <id>", "GitHub <owner/repo>".
    fn label(&self) -> String;

    /// The authority phrase of anchor messages ("the official", "AUR",
    /// "GitHub").
    fn anchor_owner_label(&self) -> String {
        match self.family() {
            ProviderFamily::Arch => "the official".to_string(),
            ProviderFamily::Aur => "AUR".to_string(),
            ProviderFamily::Github => "GitHub".to_string(),
            ProviderFamily::Other => "the provider".to_string(),
        }
    }

    /// Which release-metadata policy applies in the nvchecker path.
    fn family(&self) -> ProviderFamily;

    /// PATH tools this provider shells out to. The anchoring step refuses to
    /// start (defer) when one is missing — the `curl`/`updpkgsums` gates of
    /// the fish reference; an in-process fake needs none.
    fn required_tools(&self) -> Vec<&'static str> {
        Vec::new()
    }

    /// Resolve one candidate name (pkgbase first, then every split pkgname —
    /// `hip-runtime` builds `hip-runtime-amd`, so a pkgbase-only query would
    /// silently never sync).
    fn query_name(&self, name: &str) -> Result<VersionAnswer, ProviderError>;

    /// Provider release metadata (pkgrel/epoch) for the resolved pkgver.
    fn release_metadata(
        &self,
        info: &RecipeInfo,
        pkgver: &str,
    ) -> Result<ReleaseMetadata, ProviderError>;

    /// The published checksums at the just-synced version. `Err(Outage)` is a
    /// deferral; a revision that does not carry our version is `Err(Invalid)`
    /// (anchoring to another version's checksums would describe different
    /// files) and defers as `anchoring-refused`.
    fn published_sums(
        &self,
        info: &RecipeInfo,
        version: &VersionFields,
    ) -> Result<PublishedSums, ProviderError>;

    /// The key one source entry binds to in [`VersionProvider::published_sums`],
    /// or `None` when the entry cannot bind (it then follows the loud
    /// fetch-only path). Called after `published_sums` so a GitHub handle can
    /// bind against the release tag it just fetched.
    fn anchor_key(&self, entry: &SourceEntry) -> Option<String>;

    /// Source-coverage direction check (the AUR rule). Default: covered.
    fn check_coverage(&self, _info: &RecipeInfo) -> Coverage {
        Coverage::Covered { extras: Vec::new() }
    }
}

/// The recipe facts a provider and the rewrite need: expanded arrays read the
/// way `makepkg` reads them, never guessed from text.
#[derive(Clone, Debug)]
pub struct RecipeInfo {
    /// The recipe directory.
    pub dir: PathBuf,
    /// `pkgbase`, or the single pkgname, or the directory name.
    pub pkgbase: String,
    /// Every split output name.
    pub pkgnames: Vec<String>,
    /// The expanded `source=()` array.
    pub sources: Vec<SourceEntry>,
    /// The evaluated `pkgver`.
    pub pkgver: String,
    /// The evaluated `pkgrel` (default `1`).
    pub pkgrel: String,
    /// The evaluated `epoch` (default `0`).
    pub epoch: String,
}

impl RecipeInfo {
    /// Read (or re-read, after a rewrite) the recipe's evaluated facts.
    pub fn read(recipe_dir: &Path) -> Result<RecipeInfo, EvalError> {
        let pkgbase_var = pkgbuild_var(recipe_dir, "pkgbase").unwrap_or_default();
        let pkgnames = pkgbuild_array_checked(recipe_dir, "pkgname")?;
        let pkgbase = if !pkgbase_var.is_empty() {
            pkgbase_var
        } else if pkgnames.len() == 1 {
            pkgnames[0].clone()
        } else {
            recipe_dir
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default()
        };
        let sources = pkgbuild_array_checked(recipe_dir, "source")?
            .into_iter()
            .map(SourceEntry::new)
            .collect();
        let pkgver = pkgbuild_var(recipe_dir, "pkgver")?;
        let pkgrel = pkgbuild_var(recipe_dir, "pkgrel")?;
        let epoch = pkgbuild_var(recipe_dir, "epoch").unwrap_or_default();
        Ok(RecipeInfo {
            dir: recipe_dir.to_path_buf(),
            pkgbase,
            pkgnames,
            sources,
            pkgver,
            pkgrel: if pkgrel.is_empty() {
                "1".into()
            } else {
                pkgrel
            },
            epoch: if epoch.is_empty() { "0".into() } else { epoch },
        })
    }
}

// ---------------------------------------------------------------------------
// .SRCINFO parsing (the anchoring document)
// ---------------------------------------------------------------------------

/// Checksum map of one `.SRCINFO` document: file → (algorithm, value), read
/// from the *pkgbase* section. makepkg writes every `source =` line in order
/// and then each checksum array in order, brace-expanded and already aligned —
/// but only WITHIN one algorithm (fish ships one source with both a sha512 and
/// a b2 sum, so a flat list is not aligned). Only the first contiguous run of
/// one algorithm is used, and only when it is exactly as long as the source
/// list; an unparseable file is never an anchor. `SKIP`/empty values are
/// absent from the map (they are refresh-only).
pub fn srcinfo_sum_map(text: &str) -> Option<(BTreeMap<String, PublishedSum>, String)> {
    let mut srcs: Vec<String> = Vec::new();
    let mut algos: Vec<String> = Vec::new();
    let mut vals: Vec<String> = Vec::new();
    for line in text.lines() {
        let t = line.trim_start();
        if srcinfo_field(t, "pkgname").is_some() {
            break;
        }
        if let Some(v) = srcinfo_field(t, "source") {
            srcs.push(v);
            continue;
        }
        for alg in ["sha256", "sha512", "b2", "md5"] {
            if let Some(v) = srcinfo_field(t, &format!("{alg}sums")) {
                algos.push(alg.to_string());
                vals.push(v);
            }
        }
    }
    if srcs.is_empty() || algos.len() < srcs.len() {
        return None;
    }
    let first = algos[0].clone();
    let run = algos.iter().take_while(|a| **a == first).count();
    if run != srcs.len() {
        return None;
    }
    let mut map = BTreeMap::new();
    for (i, src) in srcs.iter().enumerate() {
        let val = &vals[i];
        if val.is_empty() || val == "SKIP" {
            continue;
        }
        if let Some(file) = SourceEntry::new(src.clone()).filename() {
            map.insert(
                file,
                PublishedSum {
                    algorithm: first.clone(),
                    value: val.to_ascii_lowercase(),
                },
            );
        }
    }
    Some((map, first))
}

fn srcinfo_field<'a>(line: &'a str, field: &str) -> Option<String> {
    let rest = line.strip_prefix(field)?;
    let v = rest.trim_start().strip_prefix('=')?;
    Some(v.trim_start().to_string())
}

/// The base-section scalar of a provider `.SRCINFO` (`pkgbase`, `pkgver`,
/// `pkgrel`, `epoch`), read up to the first `pkgname` line.
pub fn srcinfo_base_value(text: &str, field: &str) -> Option<String> {
    for line in text.lines() {
        let t = line.trim_start();
        if srcinfo_field(t, "pkgname").is_some() {
            break;
        }
        if let Some(v) = srcinfo_field(t, field) {
            return Some(v);
        }
    }
    None
}

/// The base-section `source =` lines of a provider `.SRCINFO` — the coverage
/// direction check reads these verbatim.
pub fn srcinfo_base_sources(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let t = line.trim_start();
        if srcinfo_field(t, "pkgname").is_some() {
            break;
        }
        if let Some(v) = srcinfo_field(t, "source") {
            out.push(v);
        }
    }
    out
}

/// Coverage direction, the 2026-10-07 rule: every recipe source must appear
/// verbatim in the published list; a published superset is valid and its
/// extras are reported; a recipe superset refuses.
pub fn source_coverage(recipe_sources: &[SourceEntry], published: &[String]) -> Coverage {
    if recipe_sources.is_empty() && !published.is_empty() {
        return Coverage::NotCovered {
            missing: published.to_vec(),
        };
    }
    let mut missing = Vec::new();
    for s in recipe_sources {
        if !published.iter().any(|p| *p == s.0) {
            missing.push(s.0.clone());
        }
    }
    if !missing.is_empty() {
        return Coverage::NotCovered { missing };
    }
    let extras = published
        .iter()
        .filter(|p| !recipe_sources.iter().any(|s| s.0 == **p))
        .cloned()
        .collect();
    Coverage::Covered { extras }
}

// ---------------------------------------------------------------------------
// Hashing (the artifact mediates: algorithms need not match)
// ---------------------------------------------------------------------------

/// Hash bytes with a provider-published algorithm. sha256/sha512 are native
/// (sha2); md5/b2 ride their coreutils tools through PATH like the fish
/// reference's `"$alg"sum`. `None` = unsupported algorithm.
pub fn hash_bytes(alg: &str, data: &[u8]) -> Option<String> {
    match alg {
        "sha256" => {
            use sha2::{Digest, Sha256};
            Some(hex(&Sha256::digest(data)))
        }
        "sha512" => {
            use sha2::{Digest, Sha512};
            Some(hex(&Sha512::digest(data)))
        }
        // md5/b2 ride their coreutils tools through PATH like the fish
        // engine and [`hash_file`] (no in-process MD5/BLAKE2 dependency):
        // the bytes go to the tool's stdin and the first output field is the
        // digest. A missing tool or failed run is a non-answer — callers
        // report "could not recompute", never a confident wrong sum.
        "md5" | "b2" => {
            let tool = if alg == "md5" { "md5sum" } else { "b2sum" };
            let mut child = gsa_model::privilege::build_command(tool)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .ok()?;
            {
                let mut stdin = child.stdin.take()?;
                stdin.write_all(data).ok()?;
            }
            let out = child.wait_with_output().ok()?;
            if !out.status.success() {
                return None;
            }
            let text = String::from_utf8_lossy(&out.stdout);
            text.split_whitespace().next().map(|s| s.to_string())
        }
        _ => None,
    }
}
// W5 — the snapshot-pin provider (`-Syu`)
// ---------------------------------------------------------------------------
//
// A snapshot recipe is a recipe whose PRIMARY `source=()` entry carries
// `#commit=<sha>`: the pin IS the snapshot (contract §C.1's alias is derived
// from it, never from a naming convention). This pass advances that pin to the
// last commit at or before the most recent Monday 00:00 UTC, and rewrites the
// recipe's `pkgver=` to what its own `pkgver()` computes at the new commit — in
// ONE transaction, because a pin whose version lags is a recipe that certifies
// a version it does not build (rule 18, the same "never observed apart" rule
// the pkgver/pkgrel rewrite already obeys).
//
// Evidence, not guesses: the commit comes from the recipe's OWN bare mirror in
// `SRCDEST` (never a live query at edit time — a pin placed from the network is
// unreproducible), and the version comes from EVALUATING the recipe's own
// `pkgver()` in `$srcdir` at that commit, which is exactly where makepkg runs
// it. Measured 2026-11-12 over the 98 first-source `#commit=` recipes in the
// recipe tree: 82 reproduce their committed `pkgver` byte for byte, 11 show a
// genuine pre-existing skew (the recipe was hand-edited after its pin moved),
// and 5 have no `pkgver()` to evaluate. The 11 are reported, never silently
// "fixed" — a rewrite that merely re-derives the version would hide the skew,
// so the version is compared and any disagreement is named on the report.

/// The Monday 00:00:00 UTC boundary the snapshot pin tracks, as the
/// `git rev-list --before=` operand.
///
/// The most recent Monday 00:00 UTC AT OR BEFORE `now`, so a run on a Monday
/// resolves that same day's boundary (the week it closes), never the previous
/// week's — which would make a Monday campaign re-pin to week-old data.
pub fn monday_boundary(now_unix: i64) -> String {
    const DAY: i64 = 86_400;
    let days = now_unix.div_euclid(DAY);
    // 1970-01-01 was a Thursday. Index Monday as 1.
    let weekday = (days + 3).rem_euclid(7) + 1;
    let back = weekday - 1;
    let monday = (days - back) * DAY;
    let d = monday.div_euclid(DAY);
    let (y, m, dd) = civil_from_days(d);
    format!("{y:04}-{m:02}-{dd:02}T00:00:00Z")
}

/// Days since the Unix epoch to a civil `(year, month, day)` — Howard
/// Hinnant's `civil_from_days`. Exact over the whole proleptic Gregorian range
/// an i64 of seconds can express, and it keeps the calendar math out of a date
/// crate: the boundary is one formatted string, not a timezone-aware value.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// A named refusal of the snapshot-pin pass. Every variant leaves the recipe
/// byte-identical; none invents a pin, and none reaches the network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnapshotRefusal {
    /// The recipe's primary source is not `#commit=`-pinned: a snapshot is a
    /// pin, and this recipe is not one.
    NotASnapshot {
        /// The ref the recipe actually tracks, for the message.
        tracking: String,
    },
    /// The ref could not be resolved in the mirror at all.
    RefUnresolvable {
        /// The ref spelling that failed.
        reference: String,
    },
    /// No commit at or before the Monday boundary exists for this ref.
    NoCommitBeforeBoundary {
        /// The boundary timestamp.
        boundary: String,
    },
    /// The mirror is absent from `SRCDEST`.
    MirrorMissing {
        /// The path that was expected.
        path: String,
    },
    /// The mirror directory exists but is not a usable git repository — its
    /// `refs/` was removed, so git answers "not a git repository" and every
    /// candidate ref fails. Distinct from [`Self::MirrorMissing`]: the
    /// evidence is present and corrupt, not absent, and `ref-unresolvable`
    /// would name a ref spelling fault that does not exist here.
    MirrorUnusable {
        /// The mirror path.
        path: String,
        /// Git's own words, so the operator sees the real evidence.
        detail: String,
    },
    /// The recipe has no `pkgver()` to evaluate, so the version a pin implies
    /// cannot be derived here.
    PkgverFunctionMissing,
    /// Recipe code ran and failed to compute a version.
    PkgverExecutionFailed { detail: String },
    /// Git could not compare the recorded and candidate commits.
    AncestryProbeFailed { detail: String },
    /// Git could not establish the mirror ref evidence.
    RefProbeFailed { detail: String },
    /// The recipe's own `pkgver()` could not be evaluated at the new commit.
    PkgverEvaluationFailed {
        /// The tool's own words (its last line), for the message.
        detail: String,
    },
    /// The evaluated version is not a value makepkg accepts in `pkgver=`.
    PkgverUnsafe {
        /// The value the recipe's `pkgver()` produced.
        value: String,
    },
}

impl SnapshotRefusal {
    /// The stable keyword the run record and fixtures assert on.
    pub fn keyword(&self) -> &'static str {
        match self {
            SnapshotRefusal::NotASnapshot { .. } => "not-a-snapshot",
            SnapshotRefusal::RefUnresolvable { .. } => "ref-unresolvable",
            SnapshotRefusal::NoCommitBeforeBoundary { .. } => "no-commit-before-boundary",
            SnapshotRefusal::MirrorMissing { .. } => "mirror-missing",
            SnapshotRefusal::MirrorUnusable { .. } => "mirror-unusable",
            SnapshotRefusal::PkgverFunctionMissing => "pkgver-function-missing",
            SnapshotRefusal::AncestryProbeFailed { .. } => "ancestry-probe-failed",
            SnapshotRefusal::RefProbeFailed { .. } => "ref-probe-failed",
            SnapshotRefusal::PkgverEvaluationFailed { .. }
            | SnapshotRefusal::PkgverExecutionFailed { .. } => "pkgver-evaluation-failed",
            SnapshotRefusal::PkgverUnsafe { .. } => "pkgver-unsafe",
        }
    }

    /// The loud one-line reason, naming the value it refused on.
    pub fn message(&self) -> String {
        match self {
            SnapshotRefusal::NotASnapshot { tracking } => format!(
                "this recipe is not a snapshot: it tracks '{tracking}', not a #commit= pin"
            ),
            SnapshotRefusal::RefUnresolvable { reference } => {
                format!("cannot resolve ref '{reference}' in the source mirror")
            }
            SnapshotRefusal::NoCommitBeforeBoundary { boundary } => {
                format!("no commit at or before the snapshot boundary {boundary}")
            }
            SnapshotRefusal::MirrorMissing { path } => format!(
                "the source mirror '{path}' is absent — refusing to place a pin from the network at edit time"
            ),
            SnapshotRefusal::MirrorUnusable { path, detail } => format!(
                "the source mirror '{path}' exists but is not a usable git repository ({detail}) — repair it with 'gsa -Md --fix', or delete it to re-fetch"
            ),
            SnapshotRefusal::AncestryProbeFailed { detail }
            | SnapshotRefusal::RefProbeFailed { detail } => detail.clone(),
            SnapshotRefusal::PkgverFunctionMissing => {
                "the recipe has no pkgver() function, so the version its pin implies cannot be derived — pin it by hand".to_string()
            }
            SnapshotRefusal::PkgverEvaluationFailed { detail }
            | SnapshotRefusal::PkgverExecutionFailed { detail } => format!(
                "the recipe's pkgver() could not be evaluated at the new commit ({detail})"
            ),
            SnapshotRefusal::PkgverUnsafe { value } => format!(
                "the recipe's pkgver() produced '{value}', which is not a legal pkgver value"
            ),
        }
    }
}

/// What the snapshot pass reads out of a recipe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotSource {
    /// The git URL with the `#fragment` stripped.
    pub url: String,
    /// The `#commit=` value currently recorded.
    pub commit: String,
    /// The name makepkg gives the entry — the `SRCDEST` mirror's directory
    /// name, and the name of the checkout `pkgver()` runs inside.
    pub name: String,
    /// `_snapshot_ref=<ref>` when the recipe records the branch its pin
    /// replaced; `None` means the mirror's default ref.
    pub snapshot_ref: Option<String>,
}

/// The `git` command shape every site in this pass shares: agent and root
/// shells inject `safe.bareRepository=explicit` (which makes a bare mirror
/// unusable) plus filter config that would change archived or diffed bytes.
fn snapshot_git() -> Command {
    let mut cmd = Command::new("git");
    cmd.env("GIT_CONFIG_COUNT", "0")
        .env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

/// Verify that a candidate advances the recorded snapshot on its mirror.
pub fn snapshot_is_ancestor(
    mirror: &Path,
    previous: &str,
    candidate: &str,
) -> Result<bool, String> {
    let valid = |sha: &str| {
        (7..=64).contains(&sha.len()) && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
    };
    if !valid(previous) || !valid(candidate) {
        return Err("snapshot ancestry requires hexadecimal commit IDs".into());
    }
    let probe = || {
        format!(
            "git merge-base in {} comparing {previous} to {candidate}",
            mirror.display()
        )
    };
    let status = gsa_model::privilege::build_command("git")
        .env("GIT_CONFIG_COUNT", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .arg("-C")
        .arg(mirror)
        .args(["merge-base", "--is-ancestor", previous, candidate])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|error| format!("{} could not start: {error}", probe()))?;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(format!(
            "{} returned {status}; check that the source mirror contains both commits",
            probe()
        )),
    }
}

/// Recreate the `refs/` directory a bare mirror is required to have.
///
/// Safe by construction: only `refs/` is touched. Every loose ref of a mirror
/// makepkg wrote is already in `packed-refs`, so restoring an empty `refs/`
/// tree repairs the repository without losing or re-fetching anything
/// (measured 2026-11-15: 208 of 505 mirrors swept, all with `packed-refs`
/// intact and none with a loose ref left). A mirror broken some other way
/// stays unusable and the caller reports it.
///
/// The pass runs as root under `sudo gsa -Syu`, but the mirror is build-user
/// working data, so the new level is handed back (rule 60): a root-owned
/// `refs/` would make the next build-user `git fetch` fail.
pub fn ensure_mirror_refs(path: &Path) -> Result<(), String> {
    let refs = path.join("refs");
    std::fs::create_dir_all(&refs).map_err(|e| format!("cannot create {}: {e}", refs.display()))?;
    gsa_model::privilege::own_to_build_user(&refs)
        .map_err(|e| format!("cannot hand {} to the build user: {e}", refs.display()))
}

/// Read the primary source of a PKGBUILD and decide whether it is a snapshot.
///
/// The array is the one the BUILD reads (`pkgbuild_array_checked` evaluates
/// the PKGBUILD the way makepkg does), because a token-shaped scrape of the
/// source text gets `…{,.sig}` brace pairs and `$pkgver` wrong.
pub fn snapshot_source(recipe_dir: &Path) -> Result<SnapshotSource, SnapshotRefusal> {
    let sources = pkgbuild_array_checked(recipe_dir, "source").map_err(|_| {
        SnapshotRefusal::RefUnresolvable {
            reference: "<unreadable source array>".to_string(),
        }
    })?;
    let primary = match sources.first() {
        Some(s) => SourceEntry::new(s.clone()),
        None => {
            return Err(SnapshotRefusal::NotASnapshot {
                tracking: "<no sources>".to_string(),
            })
        }
    };
    let Some(url) = primary.url() else {
        return Err(SnapshotRefusal::NotASnapshot {
            tracking: "<an in-tree file>".to_string(),
        });
    };
    if primary.vcs().is_none() {
        return Err(SnapshotRefusal::NotASnapshot {
            tracking: "<a non-VCS download>".to_string(),
        });
    }
    let (base, fragment) = match url.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (url, None),
    };
    // `?signed` is makepkg's verification suffix, not part of the ref name.
    let fragment = fragment.map(|f| f.strip_suffix("?signed").unwrap_or(f));
    let commit = match fragment {
        Some(f) => match f.strip_prefix("commit=") {
            Some(sha) if !sha.is_empty() => sha.to_string(),
            _ => {
                return Err(SnapshotRefusal::NotASnapshot {
                    tracking: format!("#{f}"),
                })
            }
        },
        None => {
            return Err(SnapshotRefusal::NotASnapshot {
                tracking: "the default ref".to_string(),
            })
        }
    };
    // The mirror/checkout name is makepkg's own `get_filename` (see
    // `makepkg_git_name`): an explicit `name::` prefix wins verbatim, a bare
    // URL is basename-truncated at the first `.git` so `…/git.git` fetches
    // into `SRCDEST/git`.
    let Some(name) = makepkg_git_name(&primary) else {
        return Err(SnapshotRefusal::NotASnapshot {
            tracking: "<a source with no fetch name>".to_string(),
        });
    };
    if name.is_empty() {
        return Err(SnapshotRefusal::NotASnapshot {
            tracking: "<a source whose fetch name is empty after makepkg's .git strip>".to_string(),
        });
    }
    // `_snapshot_ref=` is a plain PKGBUILD variable: makepkg's source-fragment
    // grammar accepts exactly one `#` fragment, so the branch a pin replaced
    // has to be recorded here.
    let snapshot_ref = match pkgbuild_var(recipe_dir, "_snapshot_ref") {
        Ok(v) if !v.trim().is_empty() => Some(v.trim().to_string()),
        _ => None,
    };
    Ok(SnapshotSource {
        url: base.to_string(),
        commit,
        name,
        snapshot_ref,
    })
}

/// The candidate ref spellings, in resolution order.
///
/// A mirror can carry a TAG named like the branch and git resolves the
/// ambiguous bare name to the tag — `autofdo-git` was pinned to a 2024 tag
/// this way and its build died on `unknown target create_llvm_prof`. So the
/// fully qualified remote-tracking ref is tried first, then the local branch,
/// and only then the bare name.
pub fn snapshot_ref_candidates(explicit: Option<&str>) -> Vec<String> {
    match explicit {
        Some(r) => vec![
            format!("refs/remotes/origin/{r}"),
            format!("refs/heads/{r}"),
            r.to_string(),
        ],
        None => vec!["refs/remotes/origin/HEAD".to_string(), "HEAD".to_string()],
    }
}

/// Resolve the last commit at or before `boundary` for the recipe's ref,
/// reading the BARE MIRROR in `root` — never the network.
pub fn snapshot_commit_before(
    root: &Path,
    candidates: &[String],
    boundary: &str,
) -> Result<String, SnapshotRefusal> {
    let last = candidates.last().map(|s| s.as_str()).unwrap_or("HEAD");
    let failed = |stage: &str, reference: &str, error: String| {
        SnapshotRefusal::RefProbeFailed {
        detail: format!(
            "git {stage} for {reference} in {}: {error}; check that the build user can access the mirror and fetch the required refs",
            root.display()
        ),
    }
    };
    let git = || {
        let mut cmd = gsa_model::privilege::build_command("git");
        cmd.env("GIT_CONFIG_COUNT", "0")
            .env("GIT_TERMINAL_PROMPT", "0");
        cmd
    };
    let mut tip = None;
    for reference in candidates {
        let out = git()
            .arg("-C")
            .arg(root)
            .args(["rev-parse", "--verify", "--quiet", "--end-of-options"])
            .arg(format!("{reference}^{{commit}}"))
            .output()
            .map_err(|error| failed("rev-parse", reference, error.to_string()))?;
        match out.status.code() {
            Some(0) => {
                tip = Some((
                    reference,
                    String::from_utf8_lossy(&out.stdout).trim().to_owned(),
                ));
                break;
            }
            Some(1) => {}
            _ => return Err(failed("rev-parse", reference, out.status.to_string())),
        }
    }
    let Some((reference, tip)) = tip else {
        return Err(SnapshotRefusal::RefUnresolvable {
            reference: format!("{last} (mirror {})", root.display()),
        });
    };
    // `rev-list -1 --before` takes the boundary as EXCLUSIVE of anything at or
    // after it, which is exactly "last commit at or before Monday 00:00". It
    // is operands with the RESOLVED tip, never `last`: the candidate that
    // actually resolved may be any of them.
    //
    // `--first-parent` is load-bearing, not cosmetic: without it the walk
    // covers every merged side history, so the newest commit before the
    // boundary can be a commit from a project this mirror merely merged. On
    // the live `rust` mirror 25 of 30 boundaries picked off-mainline and one
    // picked a `clippy` commit, whose tree has no `compiler/` at all — a pin
    // that is not a snapshot of this project (2026-11-15).
    let out = git()
        .arg("-C")
        .arg(root)
        .args([
            "rev-list",
            "-1",
            "--first-parent",
            &format!("--before={boundary}"),
        ])
        .arg(&tip)
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let sha = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if sha.is_empty() {
                Err(SnapshotRefusal::NoCommitBeforeBoundary {
                    boundary: boundary.to_string(),
                })
            } else {
                Ok(sha)
            }
        }
        Ok(output) => Err(failed("rev-list", reference, output.status.to_string())),
        Err(error) => Err(failed("rev-list", reference, error.to_string())),
    }
}

/// One pinned VCS source the evaluation must materialize in `$srcdir`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotCheckout {
    /// The makepkg source name — the directory under `$srcdir`.
    pub name: String,
    /// The `SRCDEST` mirror the commit is read from.
    pub mirror: PathBuf,
    /// The commit to check out detached.
    pub commit: String,
}

/// Every `#commit=`-pinned VCS source of a recipe, ready to materialize.
///
/// `pkgver()` is recipe code: it may read any source's checkout, not just the
/// primary one (`onlyoffice-git` computes its version from `$srcdir/core`,
/// the SECOND source's pin, because upstream tags several build numbers onto
/// one commit). Materializing only the primary would make such a recipe
/// unevaluable and park it forever, so the whole pinned set is collected and
/// each entry is resolved to its own mirror and commit. A pinned source whose
/// mirror is absent is a deferral: the evaluation needs evidence that is not
/// here, and a partially materialized `$srcdir` can only mislead.
pub fn snapshot_checkouts(
    recipe_dir: &Path,
    src_root: &Path,
    primary: &SnapshotSource,
    resolved_commit: &str,
) -> Result<Vec<SnapshotCheckout>, SnapshotRefusal> {
    let sources = pkgbuild_array_checked(recipe_dir, "source").map_err(|_| {
        SnapshotRefusal::RefUnresolvable {
            reference: "<unreadable source array>".to_string(),
        }
    })?;
    let mut out: Vec<SnapshotCheckout> = Vec::new();
    for raw in &sources {
        let entry = SourceEntry::new(raw.clone());
        if entry.vcs().is_none() {
            continue;
        }
        let Some(url) = entry.url() else { continue };
        let Some((_, fragment)) = url.split_once('#') else {
            continue;
        };
        let fragment = fragment.strip_suffix("?signed").unwrap_or(fragment);
        let Some(commit) = fragment.strip_prefix("commit=") else {
            continue;
        };
        if commit.is_empty() {
            continue;
        }
        // The mirror/checkout name is makepkg's own `get_filename` (see
        // `makepkg_git_name`): an explicit `name::` prefix wins verbatim, a
        // bare URL is basename-truncated at the first `.git`.
        let Some(name) = makepkg_git_name(&entry) else {
            continue;
        };
        if name.is_empty() || out.iter().any(|c| c.name == name) {
            continue;
        }
        // The primary source's commit is the one the caller already resolved
        // (the pin about to be written); every other source is materialized at
        // the pin the recipe already records.
        let commit = if name == primary.name {
            resolved_commit.to_string()
        } else {
            commit.to_string()
        };
        let mirror = src_root.join(&name);
        if !mirror.is_dir() {
            return Err(SnapshotRefusal::MirrorMissing {
                path: mirror.display().to_string(),
            });
        }
        out.push(SnapshotCheckout {
            name,
            mirror,
            commit,
        });
    }
    Ok(out)
}

/// Evaluate the recipe's own `pkgver()` over a materialized `$srcdir`.
///
/// This is makepkg's own contract, not an imitation: `pkgver()` runs with
/// `$srcdir` as its working directory and with `$startdir` pointing at the
/// recipe, which is why every `cd <name>` in a `pkgver()` body lands in a
/// checkout. Each checkout is a `--shared --no-checkout` clone (hardlinked
/// objects, no second copy of the history) at its own detached commit.
pub fn snapshot_pkgver_at(
    checkouts: &[SnapshotCheckout],
    recipe_dir: &Path,
    scratch: &Path,
) -> Result<String, SnapshotRefusal> {
    let srcdir = scratch.join("srcdir");
    fs::create_dir_all(&srcdir).map_err(|_| SnapshotRefusal::PkgverEvaluationFailed {
        detail: "cannot create the scratch srcdir".to_string(),
    })?;
    for c in checkouts {
        let checkout = srcdir.join(&c.name);
        let clone = snapshot_git()
            .args(["clone", "--quiet", "--shared", "--no-checkout"])
            .arg(&c.mirror)
            .arg(&checkout)
            .output()
            .map_err(|e| SnapshotRefusal::PkgverEvaluationFailed {
                detail: format!("git clone {}: {e}", c.name),
            })?;
        if !clone.status.success() {
            return Err(SnapshotRefusal::PkgverEvaluationFailed {
                detail: summary_line(&clone.stderr),
            });
        }
        let co = snapshot_git()
            .arg("-C")
            .arg(&checkout)
            .args(["checkout", "--quiet", "--detach", &c.commit])
            .output()
            .map_err(|e| SnapshotRefusal::PkgverEvaluationFailed {
                detail: format!("git checkout {}: {e}", c.name),
            })?;
        if !co.status.success() {
            return Err(SnapshotRefusal::PkgverEvaluationFailed {
                detail: summary_line(&co.stderr),
            });
        }
    }
    // The scratch tree is engine-made (root under a privileged run) and the
    // evaluation below executes recipe code as the build user: git refuses to
    // read a repository owned by another user ("dubious ownership"), so every
    // rev-parse/describe inside pkgver() would fail. Hand the whole scratch
    // over first — the clone, its hardlinked objects and the srcdir around
    // them.
    if let Err(e) = gsa_model::privilege::own_to_build_user(scratch) {
        return Err(SnapshotRefusal::PkgverEvaluationFailed {
            detail: format!("cannot hand the pin evaluation to the build user: {e}"),
        });
    }
    // The evaluator is the recipe's own code (arbitrary shell), so it runs as
    // the build user like every other recipe evaluation (§ privilege).
    let eval_pkgdir = scratch.join("eval-pkgdir");
    let out = gsa_model::privilege::build_command("bash")
        .arg("-c")
        .arg(PKGVER_EVAL_SCRIPT)
        .arg("_")
        .arg(&srcdir)
        .arg(recipe_dir)
        .arg(&eval_pkgdir)
        .output()
        .map_err(|e| SnapshotRefusal::PkgverEvaluationFailed {
            detail: format!("bash: {e}"),
        })?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    match out.status.code() {
        Some(0) => {
            let value = stdout
                .strip_prefix("pkgver-present\n")
                .ok_or_else(|| SnapshotRefusal::PkgverExecutionFailed {
                    detail: "the evaluator returned without running pkgver()".into(),
                })?
                .trim()
                .to_string();
            if !version_value_ok(VersionField::Pkgver, &value) {
                return Err(SnapshotRefusal::PkgverUnsafe { value });
            }
            Ok(value)
        }
        Some(2) if stdout == "pkgver-absent\n" => Err(SnapshotRefusal::PkgverFunctionMissing),
        _ => Err(SnapshotRefusal::PkgverExecutionFailed {
            detail: format!("recipe evaluation returned {}", out.status),
        }),
    }
}

/// `$srcdir`/`$startdir`/`$pkgdir` set the way makepkg sets them; `pkgver()`
/// is then invoked from `$srcdir` (makepkg `run_function_safe pkgver`).
const PKGVER_EVAL_SCRIPT: &str = r#"
srcdir=$1
startdir=$2
pkgdir=$3
export srcdir startdir pkgdir
mkdir -p "$pkgdir" || exit 1
cd "$startdir" || exit 1
source ./PKGBUILD >/dev/null 2>&1 || exit 1
if [[ $(type -t pkgver) != function ]]; then
    printf 'pkgver-absent\n'
    exit 2
fi
cd "$srcdir" || exit 1
printf 'pkgver-present\n'
pkgver
"#;

/// The last non-empty stderr line of a failed tool — the operator's hint,
/// never a dump.
fn summary_line(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr)
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("no diagnostic")
        .trim()
        .to_string()
}

/// One recipe's snapshot-pin pass. Success leaves the recipe rewritten and
/// UNCOMMITTED (the maintainer reviews and commits, rule 18); every failure
/// leaves it byte-identical.
pub fn sync_snapshot(
    recipe_dir: &Path,
    repo_root: &Path,
    src_root: &Path,
    boundary: &str,
) -> SyncReport {
    let mut healed: Vec<String> = Vec::new();
    let mut report = sync_snapshot_inner(recipe_dir, repo_root, src_root, boundary, &mut healed);
    // One line per repaired mirror, on the report that made the repair, so a
    // write into the source cache is never silent.
    for note in healed {
        report.log.push(note);
    }
    report
}

/// The pass proper; `healed` collects the self-heal notes for the wrapper.
fn sync_snapshot_inner(
    recipe_dir: &Path,
    repo_root: &Path,
    src_root: &Path,
    boundary: &str,
    healed: &mut Vec<String>,
) -> SyncReport {
    let pkg = recipe_dir
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let stable_root = repo_root.join("packages").join("stable");
    if recipe_dir.starts_with(&stable_root) {
        return SyncReport::nochange(pkg, NoChangeReason::NotStableStaged);
    }
    // Absent EVIDENCE defers (retry when the mirror is there); a defective
    // RECIPE refuses. Folding the two would make one un-fetched mirror abort
    // a full-set `-Syu` (rc 3) instead of parking the recipe, and would hide a
    // genuinely un-pinnable recipe inside a retryable park. `refuse` is the
    // recipe-defect arm; `defer` is the evidence arm.
    let refuse = |class: SnapshotRefusal, restored: RestoreStatus| SyncReport {
        pkg: pkg.clone(),
        outcome: SyncOutcome::Refused {
            class: RefusalClass::UnsafeVersionText,
            message: format!("{} — {}", class.keyword(), class.message()),
            restored,
        },
        anchor: None,
        rows: Vec::new(),
        log: vec![format!("{pkg}: {}", class.message())],
    };
    let defer = |class: SnapshotRefusal| SyncReport {
        pkg: pkg.clone(),
        outcome: SyncOutcome::Deferred {
            reason: DeferReason::SourceUnfetchable,
            message: format!("{} — {}", class.keyword(), class.message()),
            restored: RestoreStatus::NothingToRestore,
        },
        anchor: None,
        rows: Vec::new(),
        log: vec![format!("{pkg}: {}", class.message())],
    };

    let source = match snapshot_source(recipe_dir) {
        Ok(s) => s,
        // Not a snapshot is not a refusal: the recipe simply is not this
        // pass's business, and reporting it as an error would refuse every
        // floating recipe in a full-set `-Syu`.
        Err(SnapshotRefusal::NotASnapshot { .. }) => {
            return SyncReport::nochange(pkg, NoChangeReason::NotASnapshot)
        }
        Err(e) => return refuse(e, RestoreStatus::NothingToRestore),
    };

    // The mirror: `SRCDEST/<makepkg source name>`. Absent is a deferral-style
    // refusal, never a network fetch — a pin placed from a live query at edit
    // time cannot be reproduced from the tree. A directory that EXISTS but is
    // not a readable repository is a different gap: corrupt evidence, not
    // missing evidence, and it is named as such rather than blamed on a ref.
    let mirror = src_root.join(&source.name);
    match gsa_model::mirror::mirror_state(&mirror) {
        gsa_model::mirror::MirrorState::Absent => {
            return defer(SnapshotRefusal::MirrorMissing {
                path: mirror.display().to_string(),
            })
        }
        gsa_model::mirror::MirrorState::Unusable { detail: _ } => {
            // Self-heal before deferring: a swept `refs/` is a complete,
            // lossless repair, and one corrupt mirror must not park a
            // recipe that is otherwise ready to pin. The ORIGINAL verdict is
            // deliberately dropped — the re-probe below is the truth.
            if let Err(heal_detail) = ensure_mirror_refs(&mirror) {
                return defer(SnapshotRefusal::MirrorUnusable {
                    path: mirror.display().to_string(),
                    detail: heal_detail,
                });
            }
            if let gsa_model::mirror::MirrorState::Unusable { detail } =
                gsa_model::mirror::mirror_state(&mirror)
            {
                // Not a `refs/` fault: report it, never guess a second repair.
                return defer(SnapshotRefusal::MirrorUnusable {
                    path: mirror.display().to_string(),
                    detail,
                });
            }
            healed.push(format!(
                "{pkg}: mirrored repository repaired (refs/ restored)"
            ));
        }
        gsa_model::mirror::MirrorState::Usable => {}
    }

    let candidates = snapshot_ref_candidates(source.snapshot_ref.as_deref());
    let sha = match snapshot_commit_before(&mirror, &candidates, boundary) {
        Ok(s) => s,
        // Both are properties of the MIRROR's contents, not of the recipe: a
        // stale or pruned clone is fixed by fetching, so these defer.
        Err(e) => return defer(e),
    };
    if sha.eq_ignore_ascii_case(&source.commit) {
        return SyncReport::nochange(pkg, NoChangeReason::MetadataCurrent);
    }

    // A move DOWN is not this pass's business: the boundary can precede the
    // pin already recorded (a re-run later in the same week). Only forward
    // moves are written, so a second `-Syu` in one week is a no-op rather than
    // a rewind.
    match snapshot_is_ancestor(&mirror, &source.commit, &sha) {
        Ok(true) => {}
        Ok(false) => return SyncReport::nochange(pkg, NoChangeReason::Current),
        Err(detail) => {
            return defer(SnapshotRefusal::AncestryProbeFailed { detail });
        }
    }

    // The version the new pin implies, from the recipe's OWN pkgver(), in the
    // working directory makepkg uses. Refusing here (never writing the pin
    // alone) is what keeps `#commit=` and `pkgver=` from ever disagreeing.
    let scratch = match ScratchDir::new("snapshot-pin", repo_root) {
        Ok(s) => s,
        Err(_) => {
            return refuse(
                SnapshotRefusal::PkgverEvaluationFailed {
                    detail: "no scratch directory for the pin evaluation".to_string(),
                },
                RestoreStatus::NothingToRestore,
            )
        }
    };
    // Every pinned source is materialized, not just the primary: pkgver() is
    // recipe code and may read any of them.
    let checkouts = match snapshot_checkouts(recipe_dir, src_root, &source, &sha) {
        Ok(c) => c,
        Err(e) => return defer(e),
    };
    let new_pkgver = match snapshot_pkgver_at(&checkouts, recipe_dir, scratch.path()) {
        Ok(v) => v,
        // No `pkgver()` at all: the version a pin implies cannot be derived,
        // so the pin is left alone and the recipe is named — a no-change, the
        // same class `sync_arch` gives a `pkgver()`-driven recipe (one
        // exempt recipe must not abort a full-set `-Syu`). A checkout or
        // evaluation that failed is an environment problem and defers.
        Err(e @ SnapshotRefusal::PkgverFunctionMissing) => {
            let message = format!("{pkg}: {}", e.message());
            let mut report = SyncReport::nochange(pkg, NoChangeReason::PkgverFunction);
            report.log = vec![message];
            return report;
        }
        Err(
            e @ (SnapshotRefusal::PkgverUnsafe { .. }
            | SnapshotRefusal::PkgverExecutionFailed { .. }),
        ) => return refuse(e, RestoreStatus::NothingToRestore),
        Err(e) => return defer(e),
    };
    // The skew the pin uncovers: the committed `pkgver` must equal what the
    // recipe's own `pkgver()` computes at the pin it RECORDS. A pin move
    // normally changes the version, so a mismatch against the NEW pin proves
    // nothing — the OLD pin has to be evaluated to tell "the version moved"
    // from "the recipe was hand-edited after its pin stopped agreeing with
    // it". Only a real move pays for the second evaluation, and a failure
    // here is not a gate: the pin rewrite below is valid either way, so an
    // unanswerable old pin simply reports no skew.
    let recorded = pkgbuild_var(recipe_dir, "pkgver").unwrap_or_default();
    let skew = if recorded.is_empty() || recorded == new_pkgver {
        None
    } else {
        // The recorded pin IS `source.commit`, so materializing at it needs no
        // second `SnapshotSource` — only a scratch tree of its own.
        let old_pkgver = ScratchDir::new("snapshot-pin-old", repo_root)
            .ok()
            .and_then(|old_scratch| {
                snapshot_checkouts(recipe_dir, src_root, &source, &source.commit)
                    .ok()
                    .and_then(|co| snapshot_pkgver_at(&co, recipe_dir, old_scratch.path()).ok())
            });
        match old_pkgver {
            Some(v) if v != recorded => Some((recorded.clone(), v)),
            _ => None,
        }
    };

    let mut tx = match RecipeTransaction::begin(recipe_dir, repo_root) {
        Ok(t) => t,
        Err(_) => {
            return refuse(
                SnapshotRefusal::PkgverEvaluationFailed {
                    detail: "no rollback-safe snapshot".to_string(),
                },
                RestoreStatus::NothingToRestore,
            )
        }
    };
    let staged = match tx.stage() {
        Ok(p) => p,
        Err(_) => {
            let restored = tx.restore();
            return refuse(
                SnapshotRefusal::PkgverEvaluationFailed {
                    detail: "cannot stage the pin rewrite".to_string(),
                },
                restored,
            );
        }
    };

    let text = match fs::read_to_string(&staged) {
        Ok(t) => t,
        Err(_) => {
            let restored = tx.restore();
            return refuse(
                SnapshotRefusal::PkgverEvaluationFailed {
                    detail: "cannot read the staged PKGBUILD".to_string(),
                },
                restored,
            );
        }
    };
    // The fragment is rewritten by its VALUE, not by a source-text pattern:
    // the pin may be spelled `#commit=$_commit`, `#commit=${_commit}` or
    // literally, and a pattern that guesses wrong either misses (leaving a
    // pin nobody moved) or matches an unrelated sha.
    let Some(rewritten) = rewrite_snapshot_pin(&text, &source.commit, &sha) else {
        let restored = tx.restore();
        return refuse(
            SnapshotRefusal::NotASnapshot {
                tracking: "<the pinned fragment is not spelled in the PKGBUILD text>".to_string(),
            },
            restored,
        );
    };
    let rewritten = rewrite_lines(&rewritten, "pkgver=", &format!("pkgver={new_pkgver}"));
    if write_atomic(&staged, &rewritten).is_err() {
        let restored = tx.restore();
        return refuse(
            SnapshotRefusal::PkgverEvaluationFailed {
                detail: "cannot write the staged PKGBUILD".to_string(),
            },
            restored,
        );
    }

    if tx.publish().is_err() {
        let restored = tx.restore();
        return refuse(
            SnapshotRefusal::PkgverEvaluationFailed {
                detail: "cannot publish the pin rewrite".to_string(),
            },
            restored,
        );
    }

    // The committed version moved, so the committed `.SRCINFO` is stale truth
    // from this moment — refresh it in the same pass (the Arch path's rule).
    let srcinfo = refresh_package_srcinfo(recipe_dir);
    let pkgrel = pkgbuild_var(recipe_dir, "pkgrel").unwrap_or_default();
    let new_version = format!("{new_pkgver}-{pkgrel}");
    let old_version = format!("{recorded}-{pkgrel}");
    let mut log = vec![format!(
        "{pkg}: snapshot pin {} → {} (Monday boundary {boundary})",
        short_sha(&source.commit),
        short_sha(&sha)
    )];
    if let Some((was, computed)) = &skew {
        log.push(format!(
            "{pkg}: version skew found at the OLD pin — PKGBUILD said {was}, its pkgver() computes {computed} there; both fields are now written at the new pin, review the version jump before committing"
        ));
    }
    SyncReport {
        pkg: pkg.clone(),
        outcome: SyncOutcome::VersionMoved {
            old: old_version.clone(),
            new: new_version.clone(),
            moved_sources: vec![format!(
                "pin #commit={} → {sha} (Monday boundary {boundary})",
                source.commit
            )],
        },
        anchor: None,
        rows: vec![DispositionRow::VersionSynced {
            pkg: pkg.clone(),
            old: old_version.clone(),
            new: new_version.clone(),
            provider: "Monday snapshot".to_string(),
            srcinfo,
        }],
        log,
    }
}

/// Rewrite the `#commit=<old>` fragment of the PRIMARY source entry to `<new>`,
/// by value.
///
/// The recipe may spell the pin three ways — `#commit=<sha>` literally,
/// `#commit=$_commit`, `#commit=${_commit}` — and the sha itself may live in a
/// `_commit=` line instead of the source array. Both shapes are handled by
/// value: the source fragment first, and when it is a variable reference the
/// variable's own assignment line. A pin that is not in the text at all is a
/// refusal, never a silent no-op (that would report a moved pin nobody wrote).
fn rewrite_snapshot_pin(text: &str, old: &str, new: &str) -> Option<String> {
    // 1. The literal fragment, in the source array.
    if text.contains(&format!("#commit={old}")) {
        return Some(text.replace(&format!("#commit={old}"), &format!("#commit={new}")));
    }
    // 2. The fragment references a variable (`#commit=$_commit` /
    //    `#commit=${_commit}`); the sha lives on that variable's own line.
    //    Only a variable whose CURRENT value is the pinned sha qualifies, so
    //    a same-named variable carrying another sha cannot be moved by
    //    accident.
    for line in text.lines() {
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        let name = name.trim();
        // A PKGBUILD assignment may carry a trailing comment (`_commit=<sha> #
        // = master 2023-10-07 = v2.3`); bash strips it, and so must this, or
        // the value comparison sees the comment as part of the sha.
        let value = match value.find('#') {
            Some(i) => &value[..i],
            None => value,
        };
        if value.trim().trim_matches(['"', '\'']) != old {
            continue;
        }
        if !valid_name(name) {
            continue;
        }
        // The reference must be THIS variable, so `$_commit` (unbraced) and
        // `${_commit}` both count while `$_commit_other` does not.
        let braced = format!("${{{name}}}");
        let bare = format!("${name}");
        if !text.contains(&braced) && !text.contains(&bare) {
            continue;
        }
        return Some(rewrite_lines(
            text,
            &format!("{name}="),
            &format!("{name}={new}"),
        ));
    }
    None
}

fn short_sha(sha: &str) -> String {
    sha.chars().take(12).collect()
}
#[cfg(test)]
mod tests {
    use super::{
        hash_bytes, monday_boundary, rewrite_snapshot_pin, snapshot_ref_candidates, toml_section,
        toml_str_value, NvcheckerRunner, ProviderFamily,
    };

    #[test]
    fn catalog_stock_names_do_not_downgrade_staged_content() {
        use super::*;

        struct Stock;

        impl VersionProvider for Stock {
            fn label(&self) -> String {
                "fixture stock".into()
            }

            fn family(&self) -> ProviderFamily {
                ProviderFamily::Arch
            }

            fn query_name(&self, name: &str) -> Result<VersionAnswer, ProviderError> {
                assert_eq!(name, "tk");
                Ok(VersionAnswer::Found(VersionFields {
                    epoch: "2".into(),
                    pkgver: "8.6.16".into(),
                    pkgrel: "1".into(),
                }))
            }

            fn release_metadata(
                &self,
                _: &RecipeInfo,
                _: &str,
            ) -> Result<ReleaseMetadata, ProviderError> {
                panic!("an older stock version must never supply release metadata");
            }

            fn published_sums(
                &self,
                _: &RecipeInfo,
                _: &VersionFields,
            ) -> Result<PublishedSums, ProviderError> {
                panic!("an older stock version must never supply checksums");
            }

            fn anchor_key(&self, _: &SourceEntry) -> Option<String> {
                None
            }
        }

        let dir = std::env::temp_dir().join(format!("gsa-stock-downgrade-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("PKGBUILD");
        let staged = "pkgname=tk\npkgver=9.0.1\npkgrel=2.2\nsource=()\n";
        std::fs::write(&file, staged).unwrap();
        let policy = SyncPolicy {
            repo_root: dir.clone(),
        };
        let report = sync_arch_recipe(&dir, &Stock, &policy, &["tk".into()], None);
        let actual = std::fs::read_to_string(file).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(
            matches!(
                report.outcome,
                SyncOutcome::NoChange {
                    reason: NoChangeReason::NeverDowngrade
                }
            ),
            "{:?}",
            report.outcome
        );
        assert_eq!(actual, staged);
    }

    #[test]
    fn ensure_mirror_refs_restores_a_swept_bare_mirror() {
        // The complete repair: every loose ref is already in `packed-refs`,
        // so restoring an empty `refs/` tree loses nothing and re-fetches
        // nothing. Asserted through the probe AND by resolving the sha, so a
        // `refs/` that git accepts but that points nowhere cannot pass.
        let dir = std::env::temp_dir().join(format!(
            "gsa-mirror-heal-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let work = dir.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let mirror = dir.join("mirror");
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .env("GIT_CONFIG_COUNT", "0")
                .arg("-C")
                .arg(&work)
                .args(args)
                .output()
                .expect("git runs")
        };
        assert!(git(&["init", "--quiet"]).status.success());
        assert!(git(&[
            "-c",
            "user.email=a@b",
            "-c",
            "user.name=a",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "x"
        ])
        .status
        .success());
        assert!(std::process::Command::new("git")
            .env("GIT_CONFIG_COUNT", "0")
            .args(["clone", "--quiet", "--mirror"])
            .arg(&work)
            .arg(&mirror)
            .status()
            .expect("clone runs")
            .success());
        let sha = String::from_utf8_lossy(&git(&["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();

        std::fs::remove_dir_all(mirror.join("refs")).unwrap();
        assert_ne!(
            gsa_model::mirror::mirror_state(&mirror),
            gsa_model::mirror::MirrorState::Usable,
            "the swept mirror must be unusable before the heal"
        );

        super::ensure_mirror_refs(&mirror).expect("the heal must succeed");
        assert_eq!(
            gsa_model::mirror::mirror_state(&mirror),
            gsa_model::mirror::MirrorState::Usable,
            "refs/ restoration must make the mirror readable again"
        );
        let after = String::from_utf8_lossy(
            &std::process::Command::new("git")
                .env("GIT_CONFIG_COUNT", "0")
                .arg("-c")
                .arg("safe.bareRepository=all")
                .arg("-C")
                .arg(&mirror)
                .args(["rev-parse", "HEAD"])
                .output()
                .expect("rev-parse runs")
                .stdout,
        )
        .trim()
        .to_string();
        assert_eq!(after, sha, "the heal must not move HEAD");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mirror_paths_of_lists_git_mirrors_only_and_matches_makepkg() {
        // The build gate's evidence source: it must name the SAME directory
        // makepkg will read, and nothing else. A tarball is not a mirror, an
        // svn/hg source has no bare mirror, and a `name::` prefix wins
        // verbatim (makepkg prints `${netfile%%::*}` and stops), while a bare
        // URL is truncated at the first `.git`.
        let entries: Vec<String> = [
            "alias-name::git+https://example.invalid/onlyoffice.github.io#commit=abc",
            "git+https://example.invalid/plain-repo.git#tag=v1",
            "https://example.invalid/tarball-1.0.tar.gz",
            "svn+https://example.invalid/svn-repo",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let root = std::path::Path::new("/src");
        let got = super::mirror_paths_of(&entries, root);
        let names: Vec<&str> = got.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            vec!["alias-name", "plain-repo"],
            "the mirror set must be the git sources, deduped, with makepkg's names"
        );
        assert_eq!(got[0].1, root.join("alias-name"));
        assert_eq!(got[1].1, root.join("plain-repo"));
    }

    #[test]
    fn build_mirror_paths_evaluates_a_shell_dynamic_source_array() {
        // The build gate reads the EVALUATED array, not the scan: most real
        // recipes build `source` from variables (439 of 670 in the 2026-11-15
        // tree), so a scan-only gate would guard a third of the roster. This
        // is the same evaluation the snapshot pass already runs through
        // `build_command`, and makepkg is about to source the PKGBUILD
        // anyway.
        let dir = std::env::temp_dir().join(format!(
            "gsa-mirror-paths-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("PKGBUILD"),
            "pkgname=probe\npkgver=1\n_repo=dynamic-repo\nsource=(\"git+https://example.invalid/${_repo}.git\")\n",
        )
        .unwrap();
        let got = super::build_mirror_paths(&dir, std::path::Path::new("/src"));
        assert_eq!(
            got.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            vec!["dynamic-repo"],
            "the gate must see a source array the static scan cannot read"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn build_mirror_paths_of_pkgbuild_is_empty_for_a_dynamic_source_array() {
        // The doctor's roster pass reads text and spawns no shell, so it
        // under-reports a dynamic array by design — a finding it never names
        // is the same stand-down a failed evaluation gives.
        let pkgbuild = "pkgname=probe\nsource=(\"${_repos[@]}\")\n";
        assert!(
            super::build_mirror_paths_of_pkgbuild(pkgbuild, std::path::Path::new("/src"))
                .is_empty()
        );
    }

    #[test]
    fn mirror_unusable_names_the_keyword_and_the_repair() {
        // A mirror that EXISTS but is not a git repository (its `refs/` was
        // swept) is not a ref-spelling fault: `ref-unresolvable` sent the
        // operator hunting a bad ref for a corrupt mirror (2026-11-15).
        let r = super::SnapshotRefusal::MirrorUnusable {
            path: "/src/acl".into(),
            detail: "fatal: not a git repository".into(),
        };
        assert_eq!(r.keyword(), "mirror-unusable");
        let m = r.message();
        assert!(m.contains("/src/acl"), "message names no path: {m}");
        assert!(m.contains("gsa -Md --fix"), "message names no remedy: {m}");
        assert!(
            m.contains("not a git repository"),
            "message drops git's own words: {m}"
        );
    }

    #[test]
    fn snapshot_pin_walks_the_mainline_not_a_merged_side_history() {
        // `rev-list --before` without `--first-parent` orders candidates by
        // COMMIT DATE across every merged side history, so the newest commit
        // before the boundary can come from a project this mirror merely
        // merged. Measured on the live `rust` mirror: 25 of 30 boundaries
        // picked off-mainline and one picked a `clippy` commit whose tree has
        // no `compiler/` at all (2026-11-15). The pin must be the newest
        // MAINLINE commit.
        //
        // The dates are explicit because that IS the mechanism: the side
        // commit must be strictly newer than the mainline commit before the
        // boundary, or both traversals agree and the test proves nothing.
        let dir = std::env::temp_dir().join(format!(
            "gsa-first-parent-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let work = dir.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let mirror = dir.join("mirror");
        let git = |args: &[&str], date: Option<&str>| {
            let mut cmd = std::process::Command::new("git");
            cmd.env("GIT_CONFIG_COUNT", "0")
                .arg("-C")
                .arg(&work)
                .args([
                    "-c",
                    "user.email=a@b",
                    "-c",
                    "user.name=a",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args);
            if let Some(d) = date {
                cmd.env("GIT_COMMITTER_DATE", d).env("GIT_AUTHOR_DATE", d);
            }
            let out = cmd.output().expect("git runs");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let commit = |date: &str, msg: &str| {
            git(
                &["commit", "--quiet", "--allow-empty", "-m", msg],
                Some(date),
            )
        };
        git(&["init", "--quiet", "--initial-branch=main"], None);
        commit("2026-01-01T00:00:00Z", "mainline-base");
        // The side project's commit is NEWER than mainline's next commit but
        // still before the boundary — exactly a merged foreign history.
        git(&["checkout", "--quiet", "-b", "side"], None);
        commit("2026-01-03T00:00:00Z", "side-off-mainline");
        let side = git(&["rev-parse", "HEAD"], None);
        git(&["checkout", "--quiet", "main"], None);
        commit("2026-01-02T00:00:00Z", "mainline-second");
        let mainline = git(&["rev-parse", "HEAD"], None);
        // The merge itself is dated after the boundary, so it is not a
        // candidate and only the traversal order can decide.
        git(
            &["merge", "--quiet", "--no-ff", "-m", "merge-side", "side"],
            Some("2026-01-10T00:00:00Z"),
        );

        assert!(std::process::Command::new("git")
            .env("GIT_CONFIG_COUNT", "0")
            .args(["clone", "--quiet", "--mirror"])
            .arg(&work)
            .arg(&mirror)
            .status()
            .expect("clone runs")
            .success());

        let picked = super::snapshot_commit_before(
            &mirror,
            &["refs/heads/main".to_string()],
            "2026-01-05T00:00:00Z",
        )
        .expect("the pin resolves");

        assert_eq!(
            picked, mainline,
            "the pin must be the newest MAINLINE commit, not the newer merged side tip {side}"
        );
        assert_ne!(
            picked, side,
            "the pin landed on the merged side history, which no mainline pin may do"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn hash_bytes_covers_the_coreutils_matrix() {
        // Published KATs for "abc" — BLAKE2b-512/MD5 via the coreutils tools
        // on PATH, sha256 in-process; a refactor must not silently drop an
        // algorithm (the VCS recompute reports "cannot hash a git archive
        // with <alg>" otherwise, which deferred whole recipes in production
        // on 2026-10-17).
        assert_eq!(
            hash_bytes("md5", b"abc").as_deref(),
            Some("900150983cd24fb0d6963f7d28e17f72")
        );
        assert_eq!(
            hash_bytes("b2", b"abc").as_deref(),
            Some("ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d17d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923")
        );
        assert_eq!(
            hash_bytes("sha256", b"abc").as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        assert_eq!(hash_bytes("nope", b"abc"), None);
    }

    #[test]
    fn toml_literal_strings_parse_like_basic_strings() {
        // TOML '…' literal strings are valid values; the historical strip
        // handled only "…" and fed `'git'` (quotes included) to the
        // provider classifier — bettbox/zen-browser-pgo sync-refused on it.
        let section = "source = 'git'\ngit = \"https://github.com/a/b.git\"\n";
        assert_eq!(toml_str_value(section, "source").as_deref(), Some("git"));
        assert_eq!(
            toml_str_value(section, "git").as_deref(),
            Some("https://github.com/a/b.git")
        );
    }

    #[test]
    fn toml_str_value_strips_only_matching_quote_pairs() {
        assert_eq!(toml_str_value("k = 'a\"'", "k").as_deref(), Some("a\""));
        assert_eq!(toml_str_value("k = \"a'\"", "k").as_deref(), Some("a'"));
        assert_eq!(toml_str_value("k = \"a'", "k").as_deref(), Some("\"a'"));
        assert_eq!(
            toml_str_value("k = unquoted", "k").as_deref(),
            Some("unquoted")
        );
    }

    #[test]
    fn bare_git_scheme_entry_is_classified_as_vcs() {
        let entry = super::SourceEntry::new("git://host/repo.git#commit=abc1234");
        assert_eq!(entry.vcs(), Some(super::VcsProtocol::Git));
        assert!(!super::PKGVER_EVAL_SCRIPT.contains(".gsa-pkgver-eval"));
    }

    #[test]
    fn sync_snapshot_never_touches_packages_stable() {
        let dir = std::env::temp_dir().join(format!("gsa-sync-stable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let stable_recipe = dir.join("packages/stable/demo");
        std::fs::create_dir_all(&stable_recipe).unwrap();
        let pkgbuild = stable_recipe.join("PKGBUILD");
        std::fs::write(
            &pkgbuild,
            "pkgname=demo\npkgver=1\npkgrel=1\nsource=('git+https://example.com/a.git#commit=abc1234')\n",
        )
        .unwrap();
        let report = super::sync_snapshot(&stable_recipe, &dir, &dir, "2026-11-01");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            matches!(report.outcome, super::SyncOutcome::NoChange { .. }),
            "expected NoChange on packages/stable, got {:?}",
            report.outcome
        );
    }

    #[test]
    fn pkgbuild_pkgver_rhs_checked_propagates_io_error_instead_of_none() {
        let dir = std::env::temp_dir().join(format!("gsa-pkgver-io-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let err = super::pkgbuild_pkgver_rhs_checked(&dir).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
        std::fs::create_dir_all(dir.join("PKGBUILD")).unwrap();
        let err_dir = super::pkgbuild_pkgver_rhs_checked(&dir).unwrap_err();
        assert_ne!(err_dir.kind(), std::io::ErrorKind::NotFound);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn literal_string_nvchecker_configs_classify() {
        let dir = std::env::temp_dir().join(format!("gsa-sync-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join(".nvchecker.toml");
        // bettbox's exact shape (packages/stable/bettbox/.nvchecker.toml).
        std::fs::write(
            &cfg,
            "[bettbox]\nsource = 'git'\ngit = 'https://github.com/appshubcc/Bettbox.git'\n",
        )
        .unwrap();
        let runner = NvcheckerRunner {
            config: cfg.clone(),
            repo_root: dir.clone(),
        };
        let (family, id) = runner.provider_identity("bettbox").unwrap();
        assert!(matches!(family, ProviderFamily::Github));
        assert_eq!(id, "appshubcc/Bettbox");
        // zen-browser-pgo's shape.
        std::fs::write(
            &cfg,
            "[zen]\nsource = 'github'\ngithub = 'zen-browser/desktop'\n",
        )
        .unwrap();
        let (family, id) = runner.provider_identity("zen").unwrap();
        assert!(matches!(family, ProviderFamily::Github));
        assert_eq!(id, "zen-browser/desktop");
        // an unquoted unknown source still refuses — never guessed.
        std::fs::write(&cfg, "[x]\nsource = 'codeberg'\n").unwrap();
        assert!(runner.provider_identity("x").is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn toml_section_finds_the_named_table_only() {
        let text = "[a]\nsource = 'x'\n[b]\nsource = 'y'\n";
        assert_eq!(toml_section(text, "b").as_deref(), Some("source = 'y'"));
    }

    // ── the snapshot-pin provider's pure pieces (W5) ──────────────────────
    //
    // These are the parts of the pass that can be wrong without any tool
    // running: the calendar, the ref order and the pin rewrite. A bug in any
    // of them moves a pin to the wrong commit or leaves one nobody wrote, and
    // the integration fixture cannot tell a wrong-but-consistent boundary from
    // a right one (it derives its own dates from the same boundary).

    #[test]
    fn monday_boundary_is_the_most_recent_monday_midnight_utc() {
        // Fixed instants with known weekdays. 2026-11-12 is a Thursday, so
        // the boundary is Monday 2026-11-09. A Monday resolves to THAT day
        // (the week it closes), never the previous week's — a Monday campaign
        // must not re-pin to week-old data.
        let thu_2026_11_12 = 1_794_441_600; // 2026-11-12T00:00:00Z, a Thursday
        assert_eq!(monday_boundary(thu_2026_11_12), "2026-11-09T00:00:00Z");
        // The same Monday, at 00:00:00 and at 23:59:59.
        let mon_2026_11_09 = 1_794_182_400; // 2026-11-09T00:00:00Z
        assert_eq!(monday_boundary(mon_2026_11_09), "2026-11-09T00:00:00Z");
        assert_eq!(
            monday_boundary(mon_2026_11_09 + 86_399),
            "2026-11-09T00:00:00Z"
        );
        // The Sunday before and the Sunday after.
        assert_eq!(monday_boundary(mon_2026_11_09 - 1), "2026-11-02T00:00:00Z");
        assert_eq!(
            monday_boundary(mon_2026_11_09 + 7 * 86_400),
            "2026-11-16T00:00:00Z"
        );
        // The epoch is a Thursday.
        assert_eq!(monday_boundary(0), "1969-12-29T00:00:00Z");
    }

    #[test]
    fn snapshot_ref_candidates_prefer_the_remote_tracking_ref() {
        // A mirror can carry a TAG named like the branch, and git resolves the
        // ambiguous bare name to the tag (autofdo-git was pinned to a 2024 tag
        // this way, and its build died on an unknown target). The qualified
        // ref must therefore come first, the bare name last.
        assert_eq!(
            snapshot_ref_candidates(Some("master")),
            vec![
                "refs/remotes/origin/master".to_string(),
                "refs/heads/master".to_string(),
                "master".to_string(),
            ]
        );
        // No recorded branch: the mirror's own default.
        assert_eq!(
            snapshot_ref_candidates(None),
            vec!["refs/remotes/origin/HEAD".to_string(), "HEAD".to_string(),]
        );
    }

    #[test]
    fn rewrite_snapshot_pin_moves_a_literal_fragment_by_value() {
        let text = "source=(\"x::git+https://e.invalid/x#commit=aaaa\")\n";
        let moved = rewrite_snapshot_pin(text, "aaaa", "bbbb").expect("literal fragment");
        assert!(moved.contains("#commit=bbbb"), "{moved}");
        assert!(!moved.contains("#commit=aaaa"), "{moved}");
        // A sha the text does not carry is NOT a rewrite: reporting a moved
        // pin nobody wrote is the failure this guards.
        assert_eq!(rewrite_snapshot_pin(text, "cccc", "dddd"), None);
    }

    #[test]
    fn rewrite_snapshot_pin_moves_the_variable_that_holds_the_sha() {
        // The sha may live in a `_commit=` line instead of the source array,
        // in either reference spelling — and a trailing comment must not
        // defeat the comparison (real PKGBUILDs carry `_commit=<sha> # master`).
        let text = "_commit=aaaa # = master 2023-10-07\nsource=(\"x::git+https://e.invalid/x#commit=$_commit\")\n";
        let moved = rewrite_snapshot_pin(text, "aaaa", "bbbb").expect("variable fragment");
        assert!(moved.contains("_commit=bbbb"), "{moved}");
        assert!(!moved.contains("_commit=aaaa"), "{moved}");
        // A same-named variable holding another sha is not moved by accident.
        let other = "_commit=zzzz\nsource=(\"x::git+https://e.invalid/x#commit=$_commit\")\n";
        assert_eq!(rewrite_snapshot_pin(other, "aaaa", "bbbb"), None);
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A hash attempt's outcome. `ToolMissing` is its own reason: a stripped
/// PATH must never masquerade as "cannot verify" (2026-10-17 sweep).
pub enum Hashed {
    /// The digest.
    Sum(String),
    /// The `"<alg>sum"` tool is not on PATH.
    ToolMissing(String),
    /// The file could not be read, the tool failed, or its output was
    /// unusable — an absence, never a disagreement.
    Unusable,
}

/// Hash a fetched file. md5/b2 shell out (`md5sum`/`b2sum`, PATH); a missing
/// tool is [`Hashed::ToolMissing`], never a silent "cannot verify".
pub fn hash_file(alg: &str, path: &Path) -> Hashed {
    if matches!(alg, "sha256" | "sha512") {
        let data = match fs::read(path) {
            Ok(data) => data,
            Err(_) => return Hashed::Unusable,
        };
        return match hash_bytes(alg, &data) {
            Some(sum) => Hashed::Sum(sum),
            None => Hashed::Unusable,
        };
    }
    let tool = format!("{alg}sum");
    let out = match Command::new(&tool).arg(path).output() {
        Ok(out) => out,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Hashed::ToolMissing(tool);
        }
        Err(_) => return Hashed::Unusable,
    };
    if !out.status.success() {
        return Hashed::Unusable;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let first = text.split_whitespace().next();
    match first {
        Some(first) if matches!(first.len(), 32 | 64 | 128) => {
            Hashed::Sum(first.to_ascii_lowercase())
        }
        _ => Hashed::Unusable,
    }
}

/// The outcome of recomputing a VCS source's makepkg checksum.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VcsSum {
    /// The recomputed digest.
    Sum(String),
    /// No checkout available to recompute against.
    NoCheckout,
    /// `git archive` could not reproduce the archive.
    RecomputeFailed(String),
}

/// makepkg's own checksum for one VCS source: `git archive --format tar <ref>`
/// of the checkout, hashed — reproducible on any machine, which makes the
/// provider's published value a cross-check rather than a local echo (fish
/// 4.9.3 and ccache 4.14 matched Arch byte for byte). The archive is captured
/// to memory and any git failure is a failure: a failing git must not hash
/// empty input and report a confident wrong sum. `pkgbase` scopes the
/// checkout lookup to this recipe's build tree
/// ([`gsa_model::config::checkout_roots`] with the mirror tier on: the
/// recomputation is ref-addressed, so a `SRCDEST` mirror is valid evidence
/// here even though revision probing refuses it).
pub fn vcs_source_sum(
    recipe_dir: &Path,
    pkgbase: Option<&str>,
    entry: &SourceEntry,
    alg: &str,
) -> VcsSum {
    let Some((_, value)) = entry.vcs_ref() else {
        return VcsSum::NoCheckout;
    };
    let Some(name) = entry.filename() else {
        return VcsSum::NoCheckout;
    };
    // makepkg's get_filename strips a trailing `.git` (the clone of
    // …/pipewire.git lands in `pipewire`), while the provider map is keyed by
    // the URL spelling — try both (2026-09-30).
    let stripped = name.strip_suffix(".git").unwrap_or(&name).to_string();
    let roots = gsa_model::config::checkout_roots(recipe_dir, pkgbase, true);
    let mut repo = None;
    'outer: for root in &roots {
        for cand in [&name, &stripped] {
            let p = root.join(cand);
            if p.is_dir() {
                repo = Some(p);
                break 'outer;
            }
        }
    }
    let Some(repo) = repo else {
        return VcsSum::NoCheckout;
    };
    // Build-side: the checkout lives in the build user's SRCDEST/cache, and
    // `GIT_CONFIG_COUNT=0` (parity with every other git site) keeps root's or
    // an agent's git config — a tar.*.command filter would change the
    // archived bytes and thus the checksum — out of the recompute.
    let out = match gsa_model::privilege::build_command("git")
        .env("GIT_CONFIG_COUNT", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .arg("-c")
        .arg("core.abbrev=no")
        .arg("-C")
        .arg(&repo)
        .arg("archive")
        .arg("--format")
        .arg("tar")
        .arg(&value)
        .output()
    {
        Ok(o) => o,
        Err(e) => return VcsSum::RecomputeFailed(format!("{e}")),
    };
    if !out.status.success() {
        return VcsSum::RecomputeFailed(format!("git archive exited {}", out.status));
    }
    match hash_bytes(alg, &out.stdout) {
        Some(s) => VcsSum::Sum(s),
        None => VcsSum::RecomputeFailed(format!("cannot hash a git archive with {alg}")),
    }
}

// ---------------------------------------------------------------------------
// Production providers (PATH-shelling)
// ---------------------------------------------------------------------------

/// The Arch official provider: versions from `pacman -Si` (`LC_ALL=C` so the
/// not-found text is the parseable English spelling), published checksums
/// from the official packaging repo's `.SRCINFO`
/// (`gitlab.archlinux.org/archlinux/packaging/packages/<name>/-/raw/<ref>/.SRCINFO`,
/// `main` first with the version's own tag `<pkgver>-<pkgrel>` as fallback —
/// `main` can be ahead of the repos, bash 5.3.20 vs 5.3.15).
#[derive(Clone, Debug, Default)]
pub struct ArchOfficial;

pub fn arch_version(name: &str, conf: Option<&Path>) -> Result<VersionAnswer, ProviderError> {
    let mut command = Command::new("pacman");
    command.env("LC_ALL", "C").arg("-Si");
    if let Some(conf) = conf {
        command.arg("--config").arg(conf);
    }
    if name.starts_with('-') {
        command.arg("--");
    }
    let out = command
        .arg(name)
        .output()
        .map_err(|e| ProviderError::ToolMissing(format!("pacman: {e}")))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let err_text = String::from_utf8_lossy(&out.stderr).to_string();
    let combined = format!("{text}{err_text}");
    if out.status.success() {
        let version = text
            .lines()
            .find_map(|line| line.strip_prefix("Version"))
            .and_then(|line| line.trim_start().strip_prefix(':'))
            .and_then(|version| VersionFields::parse(version.trim()));
        return Ok(match version {
            Some(version) => VersionAnswer::Found(version),
            None => VersionAnswer::QueryFailed("pacman returned no readable Version field".into()),
        });
    }
    let missing = format!("error: package '{name}' was not found");
    if combined.lines().any(|line| line.trim() == missing) {
        return Ok(VersionAnswer::UnknownName);
    }
    Ok(VersionAnswer::QueryFailed(format!(
        "pacman -Si returned {}",
        out.status
    )))
}

impl VersionProvider for ArchOfficial {
    fn label(&self) -> String {
        "Arch repo".to_string()
    }

    fn family(&self) -> ProviderFamily {
        ProviderFamily::Arch
    }

    fn required_tools(&self) -> Vec<&'static str> {
        vec!["curl"]
    }

    fn query_name(&self, name: &str) -> Result<VersionAnswer, ProviderError> {
        arch_version(name, None)
    }

    fn release_metadata(
        &self,
        _info: &RecipeInfo,
        _pkgver: &str,
    ) -> Result<ReleaseMetadata, ProviderError> {
        // Arch's release metadata is the repo `Version` parse itself.
        Err(ProviderError::Unsupported(
            "Arch release metadata comes from pacman -Si".into(),
        ))
    }

    fn published_sums(
        &self,
        info: &RecipeInfo,
        version: &VersionFields,
    ) -> Result<PublishedSums, ProviderError> {
        let mut candidates = vec![info.pkgbase.clone()];
        candidates.extend(info.pkgnames.iter().cloned());
        let mut tried: Vec<String> = Vec::new();
        let mut seen: Option<(String, String)> = None;
        for c in candidates {
            if c.is_empty() || tried.contains(&c) {
                continue;
            }
            tried.push(c.clone());
            for ref_name in [
                "main".to_string(),
                format!("{}-{}", version.pkgver, version.pkgrel),
            ] {
                let url = format!(
                    "https://gitlab.archlinux.org/archlinux/packaging/packages/{c}/-/raw/{ref_name}/.SRCINFO"
                );
                let text = match fetch_to_string(&url)? {
                    Some(t) => t,
                    None => continue,
                };
                if text.trim().is_empty() {
                    continue;
                }
                // A revision that does not carry our pkgver is no anchor: it
                // describes different files.
                let v = srcinfo_base_value(&text, "pkgver").unwrap_or_default();
                if v.is_empty() {
                    continue;
                }
                if v == version.pkgver {
                    let (map, _) = srcinfo_sum_map(&text).ok_or_else(|| {
                        ProviderError::Invalid(format!(
                            "the official .SRCINFO for {c} does not line its sources up with its checksums, so it cannot be used as an anchor"
                        ))
                    })?;
                    let mut extras = Vec::new();
                    for key in map.keys() {
                        if !info
                            .sources
                            .iter()
                            .any(|s| s.filename().as_deref() == Some(key.as_str()))
                        {
                            extras.push(key.clone());
                        }
                    }
                    return Ok(PublishedSums {
                        entries: map,
                        extras,
                        published_id: c.clone(),
                    });
                }
                seen = Some((c.clone(), v));
            }
        }
        Err(match seen {
            Some((c, v)) => ProviderError::Invalid(format!(
                "pkgver was synced, but the official packaging repo carries {v} (read from the .SRCINFO of the official {c} packaging repo; anchoring to another version's checksums would describe different files)"
            )),
            None => ProviderError::Invalid(format!(
                "the official Arch packaging repo carries no revision of {} at that version to anchor the checksums to",
                info.pkgbase
            )),
        })
    }

    fn anchor_key(&self, entry: &SourceEntry) -> Option<String> {
        entry.filename()
    }
}

/// Fetch a URL with `curl` through PATH. `Ok(None)` = a clean HTTP 404 (the
/// `main`-vs-tag fallback depends on distinguishing "absent" from "broken").
fn fetch_to_string(url: &str) -> Result<Option<String>, ProviderError> {
    let out = Command::new("curl")
        .arg("--silent")
        .arg("--show-error")
        .arg("--location")
        .arg("--max-time")
        .arg("60")
        .arg("--connect-timeout")
        .arg("10")
        .arg("--write-out")
        .arg("%{http_code}")
        .arg(url)
        .output()
        .map_err(|e| ProviderError::ToolMissing(format!("curl: {e}")))?;
    let raw = String::from_utf8_lossy(&out.stdout).to_string();
    let (body, code) = split_write_out(&raw);
    if !out.status.success() {
        return match code.as_str() {
            "404" => Ok(None),
            _ => Err(ProviderError::Outage(format!(
                "curl exit {} fetching {url}",
                out.status
            ))),
        };
    }
    match code.as_str() {
        "200" => Ok(Some(body)),
        "404" => Ok(None),
        _ => Err(ProviderError::Outage(format!("HTTP {code} fetching {url}"))),
    }
}

fn split_write_out(stdout: &str) -> (String, String) {
    // curl appends the write-out template after the body; the code is the
    // trailing 3-digit run.
    let trimmed = stdout.trim_end_matches('\n');
    if trimmed.len() >= 3 {
        let tail = &trimmed[trimmed.len() - 3..];
        if tail.chars().all(|c| c.is_ascii_digit()) {
            return (trimmed[..trimmed.len() - 3].to_string(), tail.to_string());
        }
    }
    (trimmed.to_string(), String::new())
}

/// The nvchecker runner of the opted-in path: merges a disposable
/// `old_ver.json`/`new_ver.json` state OUTSIDE the repository into a temp
/// config, runs ONLY that one section's config through `nvchecker` (PATH),
/// and reads the resolved version out of `new_ver.json` with serde_json —
/// accepting both nvchecker state shapes (the legacy flat
/// `{key: "version"}` map and the v2 envelope
/// `{"version": 2, "data": {key: {"version": …}}}` of nvchecker 2.22; the
/// flat-only reader deferred gcc-snapshot for a day, 2026-10-07).
#[derive(Clone, Debug)]
pub struct NvcheckerRunner {
    /// The recipe's `.nvchecker.toml`.
    pub config: PathBuf,
    /// Repository root for the scratch-safety gate.
    pub repo_root: PathBuf,
}

impl NvcheckerRunner {
    /// Classify the selected config section: the provider family and its
    /// identity. Unsupported version mappings refuse — never guessed.
    pub fn provider_identity(&self, key: &str) -> Result<(ProviderFamily, String), ProviderError> {
        let text = fs::read_to_string(&self.config)
            .map_err(|e| ProviderError::Invalid(format!("cannot read nvchecker config: {e}")))?;
        let section = toml_section(&text, key).ok_or_else(|| {
            ProviderError::Invalid(format!(
                "no such section {key:?} in {}",
                self.config.display()
            ))
        })?;
        let source = toml_str_value(&section, "source").unwrap_or_default();
        match source.as_str() {
            "aur" => {
                let id = toml_str_value(&section, "aur").unwrap_or_default();
                if id.is_empty()
                    || !id.chars().all(|c| {
                        c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | '+' | '-')
                    })
                    || id == "."
                    || id == ".."
                {
                    return Err(ProviderError::Invalid(
                        "section has an invalid AUR identity".into(),
                    ));
                }
                Ok((ProviderFamily::Aur, id))
            }
            "github" => {
                let id = toml_str_value(&section, "github").unwrap_or_default();
                validate_github_identity(&id)?;
                Ok((ProviderFamily::Github, id))
            }
            "git" => {
                let remote = toml_str_value(&section, "git").unwrap_or_default();
                if !remote.starts_with("https://github.com/")
                    || remote.contains('?')
                    || remote.contains('#')
                {
                    return Err(ProviderError::Unsupported(
                        "only GitHub Git sources are supported".into(),
                    ));
                }
                let id = remote
                    .trim_end_matches('/')
                    .strip_prefix("https://github.com/")
                    .unwrap_or("")
                    .strip_suffix(".git")
                    .unwrap_or_else(|| {
                        remote
                            .trim_end_matches('/')
                            .strip_prefix("https://github.com/")
                            .unwrap_or("")
                    })
                    .to_string();
                validate_github_identity(&id)?;
                Ok((ProviderFamily::Github, id))
            }
            other => Err(ProviderError::Unsupported(format!(
                "unsupported version provider source '{other}'"
            ))),
        }
    }

    /// Resolve the version for one section key with disposable state outside
    /// the repository; the state dir honours `$TMPDIR` exactly as the scratch
    /// gate does.
    pub fn resolve(&self, key: &str) -> Result<String, ProviderError> {
        let scratch = ScratchDir::new("nvcheck", &self.repo_root)
            .map_err(|e| ProviderError::Invalid(e.message))?;
        let state = scratch.path().join("state");
        fs::create_dir_all(&state).map_err(|e| ProviderError::Invalid(format!("{e}")))?;
        let oldver = state.join("old_ver.json");
        let newver = state.join("new_ver.json");
        let config_text = fs::read_to_string(&self.config)
            .map_err(|e| ProviderError::Invalid(format!("cannot read nvchecker config: {e}")))?;
        if config_text
            .lines()
            .any(|l| l.trim_start().starts_with("[__config__]"))
        {
            return Err(ProviderError::Invalid(
                "config already defines [__config__]; cannot inject resolver state".into(),
            ));
        }
        let merged = scratch.path().join("config.toml");
        let body = format!(
            "[__config__]\noldver = \"{}\"\nnewver = \"{}\"\n\n{}",
            oldver.display(),
            newver.display(),
            config_text
        );
        fs::write(&merged, body).map_err(|e| ProviderError::Invalid(format!("{e}")))?;
        // Build-domain probe: dropped to the build user like every tool that
        // can materialize or read user-home state (2026-10-17 sweep), with
        // its scratch handed over so the dropped nvchecker can write.
        gsa_model::privilege::own_to_build_user(scratch.path()).map_err(|e| {
            ProviderError::Invalid(format!("cannot hand nvchecker scratch over: {e}"))
        })?;
        let out = gsa_model::privilege::build_command("nvchecker")
            .arg("-c")
            .arg(&merged)
            .output()
            .map_err(|e| ProviderError::ToolMissing(format!("nvchecker: {e}")))?;
        if !out.status.success() {
            // Exit 127 is a shell's "command not found" — the provider tool is
            // absent, not outaged (I1-ivy-3: it used to read as a genuine
            // upstream failure, and neither remedy was discoverable).
            if out.status.code() == Some(127) {
                return Err(ProviderError::ToolMissing(
                    "nvchecker: not found on PATH (exit 127)".to_string(),
                ));
            }
            return Err(ProviderError::Outage(format!(
                "nvchecker failed for {} key {key} (exit {})",
                self.config.display(),
                out.status
            )));
        }
        let raw = fs::read_to_string(&newver)
            .map_err(|e| ProviderError::Invalid(format!("cannot read new_ver.json: {e}")))?;
        let value: serde_json::Value = serde_json::from_str(&raw)
            .map_err(|e| ProviderError::Invalid(format!("cannot parse new_ver.json: {e}")))?;
        let table = match (value.get("version"), value.get("data")) {
            (Some(_), Some(data)) if data.is_object() => data.clone(),
            _ => value.clone(),
        };
        let entry = table.get(key).and_then(|e| match e {
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Object(_) => {
                e.get("version").and_then(|v| v.as_str()).map(String::from)
            }
            _ => None,
        });
        match entry {
            Some(v) if !v.is_empty() && !v.chars().any(|c| c.is_whitespace()) => Ok(v),
            _ => Err(ProviderError::Invalid(format!(
                "new_ver.json has no version for key {key:?}"
            ))),
        }
    }
}

fn validate_github_identity(id: &str) -> Result<(), ProviderError> {
    let parts: Vec<&str> = id.split('/').collect();
    let ok = parts.len() == 2
        && parts.iter().all(|p| {
            !p.is_empty()
                && *p != "."
                && *p != ".."
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        });
    if ok {
        Ok(())
    } else {
        Err(ProviderError::Invalid(
            "section has an invalid GitHub identity".into(),
        ))
    }
}

/// Minimal strict section reader for `.nvchecker.toml`: finds `[key]` and
/// returns its lines. Anything it cannot classify is refused by the caller,
/// never guessed.
fn toml_section(text: &str, key: &str) -> Option<String> {
    let mut lines = Vec::new();
    let mut in_section = false;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            if in_section {
                break;
            }
            if t == format!("[{key}]") {
                in_section = true;
            }
            continue;
        }
        if in_section {
            lines.push(line.to_string());
        }
    }
    if in_section {
        Some(lines.join("\n"))
    } else {
        None
    }
}

fn toml_str_value(section: &str, key: &str) -> Option<String> {
    for line in section.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix(key) {
            let rest = rest.trim_start();
            if let Some(v) = rest.strip_prefix('=') {
                let v = v.trim();
                // TOML basic strings ("…") and literal strings ('…') are both
                // valid value spellings — strip a MATCHING pair only (the
                // historical double-quote-only strip fed `'git'` verbatim to
                // the provider classifier, which matched no source and
                // refused the sync — the bettbox/zen-browser-pgo class,
                // 2026-10-25).
                let quoted = v.len() >= 2
                    && ((v.starts_with('"') && v.ends_with('"'))
                        || (v.starts_with('\'') && v.ends_with('\'')));
                let v = if quoted { &v[1..v.len() - 1] } else { v };
                return Some(v.to_string());
            }
        }
    }
    None
}

/// The AUR provider of the opted-in path: version via [`NvcheckerRunner`],
/// `pkgrel`/`epoch` and published checksums from the AUR's `.SRCINFO`
/// (`aur.archlinux.org/cgit/aur.git/plain/.SRCINFO?h=<id>`). The document
/// must match the configured pkgbase and the resolved pkgver and must COVER
/// the recipe's expanded sources before it can anchor anything.
#[derive(Clone, Debug)]
pub struct AurProvider {
    /// The nvchecker runner resolving versions for this recipe.
    pub runner: NvcheckerRunner,
    /// The configured AUR identity (pkgbase).
    pub id: String,
    srcinfo: RefCell<Option<String>>,
}

impl AurProvider {
    /// Build a handle for one configured AUR identity.
    pub fn new(runner: NvcheckerRunner, id: String) -> AurProvider {
        AurProvider {
            runner,
            id,
            srcinfo: RefCell::new(None),
        }
    }

    fn fetch_srcinfo(&self) -> Result<String, ProviderError> {
        if let Some(t) = self.srcinfo.borrow().as_ref() {
            return Ok(t.clone());
        }
        let url = format!(
            "https://aur.archlinux.org/cgit/aur.git/plain/.SRCINFO?h={}",
            self.id
        );
        let text = fetch_to_string(&url)?.ok_or_else(|| {
            ProviderError::Outage(format!("AUR .SRCINFO for {} is unavailable", self.id))
        })?;
        *self.srcinfo.borrow_mut() = Some(text.clone());
        Ok(text)
    }
}

impl VersionProvider for AurProvider {
    fn label(&self) -> String {
        format!("AUR {}", self.id)
    }

    fn family(&self) -> ProviderFamily {
        ProviderFamily::Aur
    }

    fn required_tools(&self) -> Vec<&'static str> {
        vec!["curl"]
    }

    fn query_name(&self, name: &str) -> Result<VersionAnswer, ProviderError> {
        match self.runner.resolve(name) {
            Ok(v) => match VersionFields::parse(&format!("{v}-1")) {
                Some(f) => Ok(VersionAnswer::Found(f)),
                None => Ok(VersionAnswer::QueryFailed(format!(
                    "cannot express upstream version '{v}'"
                ))),
            },
            Err(ProviderError::Invalid(m)) if m.contains("no version for key") => {
                Ok(VersionAnswer::UnknownName)
            }
            Err(e) => Err(e),
        }
    }

    fn release_metadata(
        &self,
        info: &RecipeInfo,
        pkgver: &str,
    ) -> Result<ReleaseMetadata, ProviderError> {
        let text = self.fetch_srcinfo()?;
        let base = srcinfo_base_value(&text, "pkgbase").unwrap_or_default();
        let ver = srcinfo_base_value(&text, "pkgver").unwrap_or_default();
        // The document must match the configured identity, the recipe's
        // pkgbase AND the resolved pkgver — a mismatch is an AUR metadata
        // race, deferred and restored, never anchored.
        if base != self.id || base != info.pkgbase || ver != pkgver {
            return Err(ProviderError::Invalid(format!(
                "AUR .SRCINFO changed or disagrees with nvchecker (expected {} {pkgver}, got {base} {ver})",
                self.id
            )));
        }
        let pkgrel = srcinfo_base_value(&text, "pkgrel").unwrap_or_default();
        let epoch = srcinfo_base_value(&text, "epoch").unwrap_or_else(|| "0".to_string());
        if !version_value_ok(VersionField::Pkgrel, &pkgrel)
            || !version_value_ok(VersionField::Epoch, &epoch)
        {
            return Err(ProviderError::Invalid(
                "AUR .SRCINFO has an invalid pkgrel or epoch".into(),
            ));
        }
        Ok(ReleaseMetadata { pkgrel, epoch })
    }

    fn published_sums(
        &self,
        info: &RecipeInfo,
        version: &VersionFields,
    ) -> Result<PublishedSums, ProviderError> {
        let text = self.fetch_srcinfo()?;
        let base = srcinfo_base_value(&text, "pkgbase").unwrap_or_default();
        let ver = srcinfo_base_value(&text, "pkgver").unwrap_or_default();
        if base != self.id || base != info.pkgbase || ver != version.pkgver {
            return Err(ProviderError::Invalid(format!(
                "the AUR .SRCINFO for {} does not match pkgbase {} and pkgver {}",
                self.id, info.pkgbase, version.pkgver
            )));
        }
        match source_coverage(&info.sources, &srcinfo_base_sources(&text)) {
            Coverage::NotCovered { missing } => Err(ProviderError::Invalid(format!(
                "the AUR .SRCINFO for {} does not cover every source of the rewritten recipe (missing: {})",
                self.id,
                missing.join(", ")
            ))),
            Coverage::Covered { extras } => {
                let (entries, _) = srcinfo_sum_map(&text).ok_or_else(|| {
                    ProviderError::Invalid(format!(
                        "the AUR .SRCINFO for {} does not line its sources up with its checksums",
                        self.id
                    ))
                })?;
                Ok(PublishedSums {
                    entries,
                    extras,
                    published_id: self.id.clone(),
                })
            }
        }
    }

    fn anchor_key(&self, entry: &SourceEntry) -> Option<String> {
        entry.filename()
    }

    fn check_coverage(&self, info: &RecipeInfo) -> Coverage {
        match self.fetch_srcinfo() {
            Ok(text) => source_coverage(&info.sources, &srcinfo_base_sources(&text)),
            Err(_) => Coverage::NotCovered {
                missing: info.sources.iter().map(|s| s.0.clone()).collect(),
            },
        }
    }
}

/// The GitHub provider of the opted-in path: version via [`NvcheckerRunner`],
/// `pkgrel` reset to 1 only when `pkgver` moves (the pass applies that rule),
/// published asset digests from the release JSON — bound to the configured
/// repository, the release tag, and the REMOTE URL basename (never a
/// `name::url` local override).
#[derive(Clone, Debug)]
pub struct GithubProvider {
    /// The nvchecker runner resolving versions for this recipe.
    pub runner: NvcheckerRunner,
    /// The configured `owner/repo`.
    pub repo: String,
    release_tag: RefCell<Option<String>>,
    sums: RefCell<PublishedSums>,
}

impl GithubProvider {
    /// Build a handle for one configured repository.
    pub fn new(runner: NvcheckerRunner, repo: String) -> GithubProvider {
        GithubProvider {
            runner,
            repo,
            release_tag: RefCell::new(None),
            sums: RefCell::new(PublishedSums::default()),
        }
    }

    /// Fetch the release JSON for `<tag>`/`v<tag>` and build the digest map.
    /// A release without a matching digest leaves the map empty — the loud
    /// fetch-only path, never a claim of upstream verification.
    fn fetch_release(&self, pkgver: &str) -> Result<(), ProviderError> {
        let mut found = None;
        for tag in [pkgver.to_string(), format!("v{pkgver}")] {
            let url = format!(
                "https://api.github.com/repos/{}/releases/tags/{tag}",
                self.repo
            );
            let body = match fetch_to_string(&url)? {
                Some(b) => b,
                None => continue,
            };
            let value: serde_json::Value = serde_json::from_str(&body).map_err(|e| {
                ProviderError::Invalid(format!("cannot parse GitHub release JSON: {e}"))
            })?;
            if value.get("tag_name").and_then(|t| t.as_str()) != Some(tag.as_str()) {
                return Err(ProviderError::Invalid(
                    "GitHub release metadata does not match the requested tag".into(),
                ));
            }
            let assets = value
                .get("assets")
                .and_then(|a| a.as_array())
                .ok_or_else(|| {
                    ProviderError::Invalid(
                        "GitHub release metadata has no valid assets list".into(),
                    )
                })?;
            let mut entries = BTreeMap::new();
            let mut seen = BTreeSet::new();
            for asset in assets {
                let name = asset
                    .get("name")
                    .and_then(|n| n.as_str())
                    .filter(|n| !n.is_empty() && !n.contains(['\t', '\r', '\n']))
                    .ok_or_else(|| {
                        ProviderError::Invalid(
                            "GitHub release metadata contains an invalid asset name".into(),
                        )
                    })?;
                if !seen.insert(name.to_string()) {
                    return Err(ProviderError::Invalid(format!(
                        "GitHub release has duplicate asset name {name:?}"
                    )));
                }
                let Some(digest) = asset.get("digest").and_then(|d| d.as_str()) else {
                    continue; // no published digest: refresh-only
                };
                let Some((alg, value)) = digest.split_once(':') else {
                    return Err(ProviderError::Invalid(format!(
                        "GitHub asset {name:?} has an unsupported digest"
                    )));
                };
                let ok_len = matches!(
                    (alg, value.len()),
                    ("sha256", 64) | ("sha512", 128) | ("md5", 32) | ("b2", 128)
                ) && value.chars().all(|c| c.is_ascii_hexdigit());
                if !ok_len {
                    return Err(ProviderError::Invalid(format!(
                        "GitHub asset {name:?} has an unsupported digest"
                    )));
                }
                entries.insert(
                    name.to_string(),
                    PublishedSum {
                        algorithm: alg.to_string(),
                        value: value.to_ascii_lowercase(),
                    },
                );
            }
            found = Some((tag, entries));
            break;
        }
        match found {
            Some((tag, entries)) => {
                *self.release_tag.borrow_mut() = Some(tag);
                *self.sums.borrow_mut() = PublishedSums {
                    entries,
                    extras: Vec::new(),
                    published_id: self.repo.clone(),
                };
            }
            None => {
                *self.release_tag.borrow_mut() = None;
                *self.sums.borrow_mut() = PublishedSums {
                    entries: BTreeMap::new(),
                    extras: Vec::new(),
                    published_id: self.repo.clone(),
                };
            }
        }
        Ok(())
    }
}

impl VersionProvider for GithubProvider {
    fn label(&self) -> String {
        format!("GitHub {}", self.repo)
    }

    fn family(&self) -> ProviderFamily {
        ProviderFamily::Github
    }

    fn required_tools(&self) -> Vec<&'static str> {
        vec!["curl"]
    }

    fn query_name(&self, name: &str) -> Result<VersionAnswer, ProviderError> {
        match self.runner.resolve(name) {
            Ok(v) => match VersionFields::parse(&format!("{v}-1")) {
                Some(f) => Ok(VersionAnswer::Found(f)),
                None => Ok(VersionAnswer::QueryFailed(format!(
                    "cannot express upstream version '{v}'"
                ))),
            },
            Err(ProviderError::Invalid(m)) if m.contains("no version for key") => {
                Ok(VersionAnswer::UnknownName)
            }
            Err(e) => Err(e),
        }
    }

    fn release_metadata(
        &self,
        _info: &RecipeInfo,
        _pkgver: &str,
    ) -> Result<ReleaseMetadata, ProviderError> {
        // GitHub carries no separate release metadata: the pass resets pkgrel
        // to 1 when pkgver moves and retains a local pkgrel at parity.
        Ok(ReleaseMetadata {
            pkgrel: "1".to_string(),
            epoch: "0".to_string(),
        })
    }

    fn published_sums(
        &self,
        _info: &RecipeInfo,
        version: &VersionFields,
    ) -> Result<PublishedSums, ProviderError> {
        self.fetch_release(&version.pkgver)?;
        Ok(self.sums.borrow().clone())
    }

    fn anchor_key(&self, entry: &SourceEntry) -> Option<String> {
        // Bound to configured repository + release tag + remote URL basename:
        // a `name::url` source resolves its ASSET by the remote basename while
        // `name` stays the local fetched file. Anything outside the release
        // download pattern cannot bind and is refresh-only.
        let tag = self.release_tag.borrow().clone()?;
        let url = entry.url()?.to_string();
        let url = match url.find(['?', '#']) {
            Some(i) => &url[..i],
            None => &url,
        };
        let prefix = format!(
            "https://github.com/{}/releases/download/{}/",
            self.repo, tag
        );
        let asset = url.strip_prefix(&prefix)?;
        if asset.is_empty() || asset.contains('/') {
            return None;
        }
        Some(asset.to_string())
    }
}

// ---------------------------------------------------------------------------
// Anchoring
// ---------------------------------------------------------------------------

/// The exact deferral reason keys of contract §H.3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeferReason {
    /// `anchoring-refused`: the checksum anchor could not be established
    /// (provider outage, no official revision at our version, unparseable
    /// anchor, checkout not recomputable, `updpkgsums` failure, missing
    /// tools).
    AnchoringRefused,
    /// `source-unfetchable`: the sources were absent at anchoring time.
    SourceUnfetchable,
}

impl DeferReason {
    /// The §H.3 reason key, verbatim.
    pub fn key(self) -> &'static str {
        match self {
            DeferReason::AnchoringRefused => "anchoring-refused",
            DeferReason::SourceUnfetchable => "source-unfetchable",
        }
    }
}

/// The result of the RULE-18 anchoring procedure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnchorOutcome {
    /// No moved entry is a download a published checksum could describe.
    NothingToDo,
    /// Every published value matched the fetched bytes; refresh-only entries
    /// are named loudly.
    Anchored {
        /// How many entries verified against published values.
        anchored: usize,
        /// Files refreshed from the fetch with NO published value (fetch-only).
        refresh_only: Vec<String>,
        /// The identity whose revision carries the sums.
        published: String,
        /// The version the sums were anchored at.
        pkgver: String,
        /// The committed `.SRCINFO` refresh result.
        srcinfo: SrcinfoRefresh,
    },
    /// Nothing published a checksum at all — refreshed from the fetch, never
    /// claimed as upstream verification.
    RefreshOnly {
        /// Files refreshed from the fetch with NO published value.
        files: Vec<String>,
        /// The identity whose revision was queried.
        published: String,
        /// The version refreshed at.
        pkgver: String,
        /// The committed `.SRCINFO` refresh result.
        srcinfo: SrcinfoRefresh,
    },
    /// Impossible to anchor: parked, rewrite restored. Never a license to
    /// build on a fetch-generated hash.
    Defer {
        /// The §H.3 reason key.
        reason: DeferReason,
        /// The named failure.
        message: String,
        /// What the restore achieved.
        restored: RestoreStatus,
    },
    /// A source DISAGREES with the provider's published checksum — an
    /// integrity stop that stops the dispatch like a failed build and
    /// restores the recipe byte-for-byte. A different source, not a stale sum.
    IntegrityStop {
        /// The file that disagrees.
        file: String,
        /// The provider's published digest.
        want: String,
        /// What the fetched source hashes to.
        got: String,
        /// What the restore achieved.
        restored: RestoreStatus,
    },
    /// A published value exists but cannot be checked (unsupported
    /// algorithm) — anchor-or-refuse: it refuses.
    Refused {
        /// The offending file, when known.
        file: Option<String>,
        /// The named refusal.
        message: String,
        /// What the restore achieved.
        restored: RestoreStatus,
    },
}

impl AnchorOutcome {
    /// What the anchor attempt's restore achieved. Success variants have
    /// nothing to restore; failure variants report the measured status.
    pub fn restored(&self) -> RestoreStatus {
        match self {
            AnchorOutcome::Defer { restored, .. }
            | AnchorOutcome::IntegrityStop { restored, .. }
            | AnchorOutcome::Refused { restored, .. } => restored.clone(),
            _ => RestoreStatus::NothingToRestore,
        }
    }

    /// The loud log lines the fish package log and run summary carry for
    /// this outcome, in its message shape (including the refresh-only record
    /// and its attestation text).
    pub fn log_lines(&self, pkg: &str, owner: &str) -> Vec<String> {
        match self {
            AnchorOutcome::NothingToDo => Vec::new(),
            AnchorOutcome::Anchored {
                anchored,
                refresh_only,
                published,
                pkgver,
                ..
            } => {
                let mut out = Vec::new();
                if !refresh_only.is_empty() {
                    out.push(format!(
                        "⚠ {pkg}: {owner} {published} {pkgver} publishes no checksum for (refreshed from the fetch, NOT anchored):"
                    ));
                    for f in refresh_only {
                        out.push(format!("    {f}"));
                    }
                    out.push(refresh_only_attestation());
                }
                if *anchored > 0 {
                    out.push(format!(
                        "ℹ {pkg}: checksums re-anchored to {owner} {published} {pkgver} checksums, and verified against the fetched sources"
                    ));
                }
                out
            }
            AnchorOutcome::RefreshOnly {
                files,
                published,
                pkgver,
                ..
            } => {
                let mut out = vec![format!(
                    "⚠ {pkg}: {owner} {published} {pkgver} publishes no checksum for (refreshed from the fetch, NOT anchored):"
                )];
                for f in files {
                    out.push(format!("    {f}"));
                }
                out.push(refresh_only_attestation());
                out.push(format!(
                    "ℹ {pkg}: checksums refreshed for {pkgver} — {owner} {published} publishes no checksum for any moved source"
                ));
                out
            }
            AnchorOutcome::Defer {
                reason, message, ..
            } => vec![
                format!("✗ {pkg}: {message}"),
                format!(
                    "  Deferred ({}). No package was built; retry when provider metadata is available, or use '--no-sync' to build the committed version and sums. Do not treat a fetched hash as an upstream anchor.",
                    reason.key()
                ),
            ],
            AnchorOutcome::IntegrityStop {
                file, want, got, ..
            } => {
                // Owner labels carry their own article ("the official",
                // "the provider") or none ("AUR", "GitHub"), and fish's
                // wording is "the <owner> published checksum" — so the
                // article appears exactly once, never doubled.
                let owner_the = if owner.starts_with("the ") {
                    owner.to_string()
                } else {
                    format!("the {owner}")
                };
                vec![
                    format!(
                        "✗ {pkg}: refusing to build — a source does not match {owner_the} published checksum"
                    ),
                    format!("    {file}: {owner}'s published value is {want}, the fetched source hashes to {got}"),
                    "  Nothing was built or installed and the recipe was restored. A source that disagrees with a published checksum is a different source, not a stale sum.".to_string(),
                ]
            }
            AnchorOutcome::Refused { message, .. } => {
                vec![format!("✗ {pkg}: refusing to build — {message}")]
            }
        }
    }
}

fn refresh_only_attestation() -> String {
    "  Attestation: a detached signature is PGP-verified against the anchored payload at build time, a VCS source pinned by #tag/#commit is anchored to that ref, a #branch= pin tracks a branch tip — attested by the fetch (TLS) only, allowed only as a named maintenance branch (AGENTS.md rule 30) — and a plain download is attested by nothing but the fetch (TLS). Review these sums before committing; '--no-sync' builds the committed version as-is.".to_string()
}

/// The RULE-18 anchoring procedure end to end, over the *moved* entries only
/// (a pkgver rewrite that leaves `source=()` alone — 26 of the 28 stable
/// recipes pin literal versions in their URLs — leaves the committed sums
/// valid; re-anchoring those would be a false alarm).
///
/// Grading comes first: an entry the provider publishes a value for is
/// anchor-or-refuse (verified against the fetched bytes after `updpkgsums`
/// writes the recipe's own sums); an entry it publishes nothing for is
/// refresh-only and recorded loudly. `.sign`/`.sig`/`.asc` are outside
/// checksum anchoring entirely — makepkg verifies them with PGP over the
/// anchored payload, so refreshing their hash would prove nothing.
pub fn anchor_sums(
    tx: &mut RecipeTransaction,
    info: &RecipeInfo,
    provider: &dyn VersionProvider,
    version: &VersionFields,
    moved: &[SourceEntry],
    label_owner: &str,
) -> AnchorOutcome {
    // Candidates: downloads only, deduped by the name makepkg gives them.
    let mut candidates: Vec<(String, SourceEntry)> = Vec::new();
    for e in moved {
        if e.url().is_none() {
            continue;
        }
        let Some(fnm) = e.filename() else {
            continue;
        };
        if candidates.iter().any(|(f, _)| *f == fnm) {
            continue;
        }
        candidates.push((fnm, e.clone()));
    }
    if candidates.is_empty() {
        return AnchorOutcome::NothingToDo;
    }

    // Tool gates: updpkgsums writes the sums (it ships with pacman); the
    // provider declares what else its metadata fetch needs.
    for tool in std::iter::once("updpkgsums").chain(provider.required_tools()) {
        if !tool_on_path(tool) {
            let restored = tx.restore();
            return AnchorOutcome::Defer {
                reason: DeferReason::AnchoringRefused,
                message: format!(
                    "refusing to build — pkgver was synced to {}-{} and '{tool}' is missing, so the checksums cannot be refreshed or read",
                    version.pkgver, version.pkgrel
                ),
                restored,
            };
        }
    }

    let published = match provider.published_sums(info, version) {
        Ok(p) => p,
        Err(ProviderError::Unsupported(m)) => {
            let restored = tx.restore();
            return AnchorOutcome::Refused {
                file: None,
                message: m,
                restored,
            };
        }
        Err(e) => {
            let restored = tx.restore();
            return AnchorOutcome::Defer {
                reason: DeferReason::AnchoringRefused,
                message: format!(
                    "refusing to build — provider checksum metadata is unavailable ({e})"
                ),
                restored,
            };
        }
    };

    // Grade before writing.
    let mut refresh_only: Vec<String> = Vec::new();
    let mut anchored: Vec<(String, PublishedSum)> = Vec::new();
    for (fnm, entry) in &candidates {
        match provider
            .anchor_key(entry)
            .and_then(|k| published.entries.get(&k).map(|s| s.clone()))
        {
            Some(sum) => anchored.push((fnm.clone(), sum)),
            None => refresh_only.push(fnm.clone()),
        }
    }

    // Stage the sums rewrite: `updpkgsums` rewrites its build file IN PLACE,
    // so it only ever receives the staged copy — the committed PKGBUILD must
    // never be the file an external tool mutates (a crash mid-write would
    // leave the tracked recipe half-rewritten). Its result reaches the
    // recipe through the transaction's one tmp+mv publish below; the
    // anchoring semantics are unchanged, because the tool runs exactly where
    // it ran before and still fetches the bytes that are then verified
    // against the provider's published sums.
    let staged = match tx.stage() {
        Ok(s) => s,
        Err(e) => {
            let restored = tx.restore();
            return AnchorOutcome::Defer {
                reason: DeferReason::AnchoringRefused,
                message: format!(
                    "refusing to build — pkgver was synced to {}-{} but the checksum rewrite could not be staged ({})",
                    version.pkgver, version.pkgrel, e.message
                ),
                restored,
            };
        }
    };
    // Build-side command (the makepkg family): under a root supervisor this
    // is dropped to the build user like every other one — updpkgsums runs
    // makepkg internally and REFUSES root (2026-10-16 smoke: the plain spawn
    // ran as root and fzf deferred anchoring-refused on makepkg's root
    // refusal).
    let upd = match gsa_model::privilege::build_command("updpkgsums")
        .arg(&staged)
        .current_dir(&info.dir)
        .env("GIT_CONFIG_COUNT", "0")
        .output()
    {
        Ok(o) => o,
        Err(e) => {
            let restored = tx.restore();
            return AnchorOutcome::Defer {
                reason: DeferReason::AnchoringRefused,
                message: format!("'updpkgsums' could not run ({e})"),
                restored,
            };
        }
    };
    if !upd.status.success() {
        let restored = tx.restore();
        let tail = String::from_utf8_lossy(&upd.stderr);
        let tail = tail.lines().rev().take(5).collect::<Vec<_>>().join(" / ");
        return AnchorOutcome::Defer {
            reason: DeferReason::AnchoringRefused,
            message: format!(
                "refusing to build — 'updpkgsums' could not refresh the checksums (exit {}); {tail}",
                upd.status
            ),
            restored,
        };
    }

    // Bring the refreshed sums back through the transaction's atomic
    // publish: ONE rename over the recipe, never an in-place rewrite.
    if let Err(e) = tx.publish() {
        let restored = tx.restore();
        return AnchorOutcome::Defer {
            reason: DeferReason::AnchoringRefused,
            message: format!(
                "refusing to build — 'updpkgsums' refreshed the checksums but they could not be published ({})",
                e.message
            ),
            restored,
        };
    }

    // Verify the fetched sources against the provider's values. This is the
    // step that makes the refresh an anchor rather than a rubber stamp: the
    // algorithm need not match ours, because the published hash is checked
    // against the artifact and the artifact is what the recipe's own hash now
    // describes.
    let mut disagreements: Vec<(String, String, String)> = Vec::new();
    let mut unverifiable: Vec<String> = Vec::new();
    let mut refused: Vec<(String, String)> = Vec::new();
    for (fnm, sum) in &anchored {
        if !matches!(sum.algorithm.as_str(), "sha256" | "sha512" | "md5" | "b2") {
            refused.push((
                fnm.clone(),
                format!(
                    "{label_owner} publishes an algorithm this check does not know ('{}')",
                    sum.algorithm
                ),
            ));
            continue;
        }
        let entry = candidates
            .iter()
            .find(|(f, _)| f == fnm)
            .map(|(_, e)| e.clone())
            .expect("anchored entry came from candidates");
        let got = if entry.vcs().is_some() {
            match vcs_source_sum(&info.dir, Some(&info.pkgbase), &entry, &sum.algorithm) {
                VcsSum::Sum(s) => Some(s),
                VcsSum::NoCheckout => {
                    unverifiable.push(format!(
                        "{fnm}: the VCS checkout was not available to recompute {label_owner}'s {} against",
                        sum.algorithm
                    ));
                    None
                }
                VcsSum::RecomputeFailed(m) => {
                    let restored = tx.restore();
                    return AnchorOutcome::Defer {
                        reason: DeferReason::AnchoringRefused,
                        message: format!(
                            "refusing to build — the checkout could not be recomputed ({m})"
                        ),
                        restored,
                    };
                }
            }
        } else {
            match locate_fetched(&info.dir, fnm) {
                Some(p) => match hash_file(&sum.algorithm, &p) {
                    Hashed::Sum(sum) => Some(sum),
                    Hashed::ToolMissing(tool) => {
                        unverifiable.push(format!(
                            "{fnm}: '{tool}' is not on PATH, so {label_owner}'s {} checksum could not be computed",
                            sum.algorithm
                        ));
                        None
                    }
                    Hashed::Unusable => {
                        unverifiable.push(format!(
                            "{fnm}: the fetched file could not be hashed with {}, so {label_owner}'s checksum could not be applied to it",
                            sum.algorithm
                        ));
                        None
                    }
                },
                None => {
                    unverifiable.push(format!(
                        "{fnm}: not fetched into the recipe or $SRCDEST, so {label_owner}'s checksum could not be applied to it"
                    ));
                    None
                }
            }
        };
        let Some(got) = got else { continue };
        if got != sum.value {
            disagreements.push((fnm.clone(), sum.value.clone(), got));
        }
    }

    if !refused.is_empty() {
        let (file, message) = refused[0].clone();
        let restored = tx.restore();
        return AnchorOutcome::Refused {
            file: Some(file),
            message,
            restored,
        };
    }
    if !disagreements.is_empty() {
        let (file, want, got) = disagreements[0].clone();
        let restored = tx.restore();
        return AnchorOutcome::IntegrityStop {
            file,
            want,
            got,
            restored,
        };
    }
    if !unverifiable.is_empty() {
        // Every problem is an ABSENCE, not a disagreement: the anchor could
        // not be checked because the source never arrived. Park the recipe
        // (source-unfetchable); never fall back to a fetch-generated hash.
        let restored = tx.restore();
        return AnchorOutcome::Defer {
            reason: DeferReason::SourceUnfetchable,
            message: format!(
                "sources absent at anchoring time — {}",
                unverifiable.join("; ")
            ),
            restored,
        };
    }

    let srcinfo = refresh_package_srcinfo(&info.dir);
    if anchored.is_empty() {
        // Nothing published a checksum for any moved entry: refreshed from
        // the fetch, and never described as upstream verification.
        AnchorOutcome::RefreshOnly {
            files: refresh_only,
            published: published.published_id,
            pkgver: version.pkgver.clone(),
            srcinfo,
        }
    } else {
        AnchorOutcome::Anchored {
            anchored: anchored.len(),
            refresh_only,
            published: published.published_id,
            pkgver: version.pkgver.clone(),
            srcinfo,
        }
    }
}

fn locate_fetched(recipe_dir: &Path, file: &str) -> Option<PathBuf> {
    let p = recipe_dir.join(file);
    if p.is_file() {
        return Some(p);
    }
    // The resolved SRCDEST (the build user's makepkg.conf), never the raw
    // env alone — see `gsa_model::config::resolve_srcdest`.
    if let Some(srcdest) = gsa_model::config::resolve_srcdest() {
        let p = srcdest.join(file);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// PATH lookup for a required tool — resolved through PATH like every other
/// external tool this module runs, never by absolute path.
pub fn tool_on_path(tool: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| dir.join(tool).is_file())
}

// ---------------------------------------------------------------------------
// Typed sync outcomes and disposition rows
// ---------------------------------------------------------------------------

/// Why a pass had nothing to do — the rc-0 contract spelled out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoChangeReason {
    /// Not physically staged under `packages/stable` (the Arch path gate).
    NotStableStaged,
    /// `pkgver()`-driven: no literal `pkgver=` line to rewrite.
    PkgverFunction,
    /// The name is not in the repos at all (distinct from a query failure).
    UnknownInRepos,
    /// A higher local content `pkgver` is kept — a downgrade is never written
    /// (repos can game vercmp with an epoch).
    NeverDowngrade,
    /// Already at the repo version and pkgrel.
    Current,
    /// At equal pkgver a local pkgrel ahead is a deliberate bump (ripgrep's
    /// Rust PGO wave carries pkgrel 2 over the repo's 1; rewriting it back
    /// silently re-stamped a PGO build with the pre-PGO identity, 2026-09-28).
    LocalPkgrelAhead,
    /// Nothing changed (nvchecker parity).
    MetadataCurrent,
    /// The recipe's primary source is not a `#commit=` pin, so the snapshot
    /// pass has nothing to advance (it is not a refusal — most of the set is
    /// not pinned).
    NotASnapshot,
}

impl NoChangeReason {
    /// The wire/kebab name of the reason (H4's per-recipe status line and
    /// the machine `reason=` field share it).
    pub fn as_str(&self) -> &'static str {
        match self {
            NoChangeReason::NotStableStaged => "not-stable-staged",
            NoChangeReason::PkgverFunction => "pkgver-function",
            NoChangeReason::UnknownInRepos => "unknown-in-repos",
            NoChangeReason::NeverDowngrade => "never-downgrade",
            NoChangeReason::Current => "current",
            NoChangeReason::LocalPkgrelAhead => "local-pkgrel-ahead",
            NoChangeReason::MetadataCurrent => "metadata-current",
            NoChangeReason::NotASnapshot => "not-a-snapshot",
        }
    }
}

/// Named refusal classes of the rewrite path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefusalClass {
    /// The repository/provider version text cannot be written safely (`&`,
    /// `\`, `/`) — refused BEFORE the first write.
    UnsafeVersionText,
    /// The recipe's source/pkgname arrays could not be evaluated.
    EvalFailure,
    /// A staged write or publish failed; the recipe is rolled back.
    WriteFailed,
    /// The rewrite could not be made rollback-safe (scratch/snapshot).
    RollbackUnsafe,
    /// PKGBUILD lacks the literal `pkgver=`/`pkgrel=` fields version sync needs.
    MissingLiteralFields,
    /// A source disagrees with a published checksum (integrity stop).
    IntegrityStop,
}

/// A typed per-recipe sync outcome — the fish return contract (rc 0/1/2/3/4
/// and the rc-99 deferral) as data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncOutcome {
    /// rc 0: nothing to do.
    NoChange {
        /// Why not.
        reason: NoChangeReason,
    },
    /// rc 1: rewritten, and pkgver moved.
    VersionMoved {
        /// The pre-sync `pkgver-pkgrel`.
        old: String,
        /// The post-sync `pkgver-pkgrel`.
        new: String,
        /// The post-rewrite entries that differ positionally.
        moved_sources: Vec<String>,
    },
    /// rc 3: rewritten, but only pkgrel/epoch moved.
    ReleaseMoved {
        /// The pre-sync version.
        old: String,
        /// The post-sync version.
        new: String,
    },
    /// rc 2/4 class: refused or failed; the recipe is rolled back.
    Refused {
        /// Which named refusal.
        class: RefusalClass,
        /// The named failure.
        message: String,
        /// What the restore achieved.
        restored: RestoreStatus,
    },
    /// rc 4: the repo/provider QUERY failed — the committed version's
    /// freshness is UNVERIFIED. The caller defers; this never folds into
    /// "nothing to do".
    QueryFailed {
        /// The query failure text.
        message: String,
    },
    /// Unsupported expression/variable/version mapping (the rc 3/4/5
    /// refusal classes of the computed-pkgver planner).
    Unsupported {
        /// Which named planner refusal.
        class: PkgverPlanError,
        /// The named failure.
        message: String,
        /// What the restore achieved.
        restored: RestoreStatus,
    },
    /// Parked (rc 99 class) with an exact §H.3 reason key.
    Deferred {
        /// The §H.3 reason.
        reason: DeferReason,
        /// The named failure.
        message: String,
        /// What the restore achieved.
        restored: RestoreStatus,
    },
}

/// One line of the run-level `Version and checksum sync this run` block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DispositionRow {
    /// `<pkg>: <old-ver> → <new-ver> (synced with <provider>)`.
    VersionSynced {
        /// The recipe's pkgbase.
        pkg: String,
        /// Pre-sync `pkgver-pkgrel`.
        old: String,
        /// Post-sync `pkgver-pkgrel`.
        new: String,
        /// The provider label ("Arch repo", "AUR <id>", "GitHub <repo>").
        provider: String,
        /// Committed `.SRCINFO` refresh result (its failure suffix rides the
        /// same line).
        srcinfo: SrcinfoRefresh,
    },
    /// `<pkg>: checksums refreshed at <ver> — <n> anchored to <provider>,
    /// <m> refresh-only (fetch-only sums: review before committing)`.
    ChecksumsRefreshed {
        /// The recipe's pkgbase.
        pkg: String,
        /// The version the sums were refreshed at.
        ver: String,
        /// Entries anchored to published values.
        anchored: usize,
        /// The anchor authority ("the official bash", "AUR <id>", …).
        provider: String,
        /// Entries refreshed from the fetch only (fetch-only sums).
        refresh_only: usize,
        /// Committed `.SRCINFO` refresh result.
        srcinfo: SrcinfoRefresh,
    },
}

/// Render the run-level disposition block in the `docs/design/build-guide.md` shape.
/// A run never commits; the disposition of these edits is the maintainer's.
pub fn render_disposition(rows: &[DispositionRow]) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "Version and checksum sync this run (uncommitted — review with 'git diff', then commit):\n",
    );
    for row in rows {
        match row {
            DispositionRow::VersionSynced {
                pkg,
                old,
                new,
                provider,
                srcinfo,
            } => {
                out.push_str(&format!(
                    "  {pkg}: {old} → {new} (synced with {provider}){}\n",
                    srcinfo.witness_suffix()
                ));
            }
            DispositionRow::ChecksumsRefreshed {
                pkg,
                ver,
                anchored,
                provider,
                refresh_only,
                srcinfo,
            } => {
                let line = if *refresh_only > 0 {
                    format!(
                        "{pkg}: checksums refreshed at {ver} — {anchored} anchored to {provider}, {refresh_only} refresh-only (fetch-only sums: review before committing)"
                    )
                } else {
                    // The fish witness's m==0 spelling; the refreshed-at line
                    // would claim fetch-only sums that do not exist.
                    format!("{pkg}: checksums re-anchored to {provider} {ver}")
                };
                out.push_str(&format!("  {line}{}\n", srcinfo.witness_suffix()));
            }
        }
    }
    out
}

/// The typed per-recipe report of one pass; the CLI turns `rows` into the
/// disposition block and keeps `log` in the package log / run summary.
#[derive(Clone, Debug)]
pub struct SyncReport {
    /// The recipe's directory name.
    pub pkg: String,
    /// The typed outcome.
    pub outcome: SyncOutcome,
    /// The anchoring result, when the pass reached it.
    pub anchor: Option<AnchorOutcome>,
    /// Disposition rows for the run-level block.
    pub rows: Vec<DispositionRow>,
    /// The complete loud render (owner-labelled anchor lines, integrity
    /// message, provider extras note): callers print it verbatim and never
    /// re-render the anchor with a guessed owner label.
    pub log: Vec<String>,
}

impl SyncReport {
    fn nochange(pkg: String, reason: NoChangeReason) -> SyncReport {
        SyncReport {
            pkg,
            outcome: SyncOutcome::NoChange { reason },
            anchor: None,
            rows: Vec::new(),
            log: Vec::new(),
        }
    }

    /// Is this a deferral, and with which §H.3 key?
    pub fn deferral(&self) -> Option<&'static str> {
        match &self.outcome {
            SyncOutcome::Deferred { reason, .. } => Some(reason.key()),
            _ => self.anchor.as_ref().and_then(|a| match a {
                AnchorOutcome::Defer { reason, .. } => Some(reason.key()),
                _ => None,
            }),
        }
    }
}

/// Policy flags of a pass. `--no-sync` never reaches a pass — the CLI skips
/// the call entirely, which is what makes "no provider query, no rewrite, no
/// anchoring, no refusal" true by construction.
pub struct SyncPolicy {
    /// Repository root: the physical `packages/stable` placement gate and the
    /// scratch-safety check compare against it.
    pub repo_root: PathBuf,
}

// ---------------------------------------------------------------------------
// Pass 1: the Arch provider pass (untagged packages/stable)
// ---------------------------------------------------------------------------

/// The Arch provider pass over one recipe: `pacman -Si` candidates (pkgbase
/// first, then every split pkgname), the never-downgrade pkgrel policy, the
/// transactional rewrite, and — when a source moved — RULE-18 anchoring
/// against the official packaging repo. Returns rc-contract data; the recipe
/// is left rewritten and UNCOMMITTED on success, byte-identical on every
/// failure path.
pub fn sync_arch(
    recipe_dir: &Path,
    provider: &dyn VersionProvider,
    policy: &SyncPolicy,
) -> SyncReport {
    let pkg = recipe_dir
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();

    // Physical placement gate (the fish reference gates on
    // $SCRIPT_DIR/packages/stable/*): the Arch repo is the version authority
    // for untagged stable recipes only. Kept in the module — fail-safe — even
    // though the CLI filters too.
    let stable_root = policy.repo_root.join("packages").join("stable");
    if !recipe_dir.starts_with(&stable_root) {
        return SyncReport::nochange(pkg, NoChangeReason::NotStableStaged);
    }

    sync_arch_recipe(recipe_dir, provider, policy, &[], None)
}

/// Sync a recipe whose update policy explicitly selects Arch.
pub fn sync_arch_recipe(
    recipe_dir: &Path,
    provider: &dyn VersionProvider,
    policy: &SyncPolicy,
    stock: &[String],
    conf: Option<&Path>,
) -> SyncReport {
    let pkg = recipe_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    // pkgver()-driven PKGBUILDs have NO stable pkgver= line — inserting one
    // would OVERRIDE pkgver() and pin the version to the repo release,
    // defeating dev tracking. Skip them.
    match pkgbuild_pkgver_rhs_checked(recipe_dir) {
        Ok(Some(_)) => {}
        Ok(None) => return SyncReport::nochange(pkg, NoChangeReason::PkgverFunction),
        Err(e) => {
            return SyncReport {
                pkg,
                outcome: SyncOutcome::Refused {
                    class: RefusalClass::EvalFailure,
                    message: format!("cannot read {}/PKGBUILD — {e}", recipe_dir.display()),
                    restored: RestoreStatus::NothingToRestore,
                },
                anchor: None,
                rows: Vec::new(),
                log: Vec::new(),
            };
        }
    }

    let pkgnames = match pkgbuild_array_checked(recipe_dir, "pkgname") {
        Ok(n) => n,
        Err(e) => {
            return SyncReport {
                pkg,
                outcome: SyncOutcome::Refused {
                    class: RefusalClass::EvalFailure,
                    message: format!(
                        "cannot evaluate the pkgname array of {}/PKGBUILD — {e}; the recipe is named here instead of being version-synced blind",
                        recipe_dir.display()
                    ),
                    restored: RestoreStatus::NothingToRestore,
                },
                anchor: None,
                rows: Vec::new(),
                log: Vec::new(),
            };
        }
    };
    let pkgbase = {
        let b = pkgbuild_var(recipe_dir, "pkgbase").unwrap_or_default();
        if !b.is_empty() {
            b
        } else if pkgnames.len() == 1 {
            pkgnames[0].clone()
        } else {
            pkg.clone()
        }
    };
    let mut candidates: Vec<String> = vec![pkgbase.clone()];
    for n in &pkgnames {
        if !candidates.contains(n) {
            candidates.push(n.clone());
        }
    }

    if !stock.is_empty() {
        candidates = stock.to_vec();
    }

    // Query loop: "name unknown" continues to the next candidate; a real
    // query failure aborts as unverified-freshness.
    let mut found: Option<(String, VersionFields)> = None;
    let mut query_failure = None;
    for c in &candidates {
        let answer = if conf.is_some() {
            arch_version(c, conf)
        } else {
            provider.query_name(c)
        };
        match answer {
            Ok(VersionAnswer::Found(v)) => {
                found = Some((c.clone(), v));
                break;
            }
            Ok(VersionAnswer::UnknownName) => continue,
            Ok(VersionAnswer::QueryFailed(m))
            | Err(ProviderError::Invalid(m))
            | Err(ProviderError::ToolMissing(m))
            | Err(ProviderError::Outage(m)) => {
                query_failure = Some((c, m));
                break;
            }
            Err(ProviderError::Unsupported(m)) => {
                return SyncReport {
                    pkg,
                    outcome: SyncOutcome::Refused {
                        class: RefusalClass::UnsafeVersionText,
                        message: m,
                        restored: RestoreStatus::NothingToRestore,
                    },
                    anchor: None,
                    rows: Vec::new(),
                    log: Vec::new(),
                };
            }
        }
    }
    if let Some((candidate, m)) = query_failure {
        return SyncReport {
            pkg,
            outcome: SyncOutcome::QueryFailed {
                message: format!(
                    "cannot query the Arch repository version for {candidate} — the committed version's freshness is unverified: {m}"
                ),
            },
            anchor: None,
            rows: Vec::new(),
            log: Vec::new(),
        };
    }
    let Some((repo_name, repo)) = found else {
        return SyncReport::nochange(pkg, NoChangeReason::UnknownInRepos);
    };

    // The parsed pieces are about to become PKGBUILD lines; refuse a value the
    // rewrite cannot write safely BEFORE the first write.
    if !repo.validate() {
        return SyncReport {
            pkg,
            outcome: SyncOutcome::Refused {
                class: RefusalClass::UnsafeVersionText,
                message: format!(
                    "refusing to sync from a repository version this rewrite cannot write safely: '{}'",
                    repo.render()
                ),
                restored: RestoreStatus::NothingToRestore,
            },
            anchor: None,
            rows: Vec::new(),
            log: Vec::new(),
        };
    }

    let cur_pkgver = pkgbuild_var(recipe_dir, "pkgver").unwrap_or_default();
    let cur_pkgrel = {
        let r = pkgbuild_var(recipe_dir, "pkgrel").unwrap_or_default();
        if r.is_empty() {
            "1".to_string()
        } else {
            r
        }
    };

    // Never downgrade the content version — repos can game vercmp with an
    // epoch (repo "1:7.1-1" vs local "7.2-1": 7.2 content is newer, keep it).
    // vercmp when present, exact-string fallback otherwise (the fish
    // fallback: inequality reads as "repo is ahead").
    let content_order = match vercmp(&cur_pkgver, &repo.pkgver) {
        Some(order) => order,
        None if cur_pkgver == repo.pkgver => 0,
        None => -1,
    };
    if content_order > 0 {
        return SyncReport::nochange(pkg, NoChangeReason::NeverDowngrade);
    }

    if stock.is_empty() {
        if content_order == 0 {
            if cur_pkgrel == repo.pkgrel {
                return SyncReport::nochange(pkg, NoChangeReason::Current);
            }
            // A local release ahead of the repository is a deliberate bump.
            let pkgrel_cmp = vercmp(&cur_pkgrel, &repo.pkgrel).unwrap_or(0);
            if pkgrel_cmp >= 0 {
                return SyncReport::nochange(pkg, NoChangeReason::LocalPkgrelAhead);
            }
        }
    } else if cur_pkgver == repo.pkgver
        && cur_pkgrel == repo.pkgrel
        && pkgbuild_var(recipe_dir, "epoch")
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "0".into())
            == repo.epoch
    {
        return SyncReport::nochange(pkg, NoChangeReason::Current);
    }

    let pkgver_changed = cur_pkgver != repo.pkgver;
    let sources_before = match pkgbuild_array_checked(recipe_dir, "source") {
        Ok(s) => s.into_iter().map(SourceEntry::new).collect::<Vec<_>>(),
        Err(e) => {
            return SyncReport {
                pkg,
                outcome: SyncOutcome::Refused {
                    class: RefusalClass::EvalFailure,
                    message: format!("cannot evaluate the PKGBUILD source array — {e}"),
                    restored: RestoreStatus::NothingToRestore,
                },
                anchor: None,
                rows: Vec::new(),
                log: Vec::new(),
            };
        }
    };

    let mut tx = match RecipeTransaction::begin(recipe_dir, &policy.repo_root) {
        Ok(t) => t,
        Err(e) => {
            return SyncReport {
                pkg,
                outcome: SyncOutcome::Refused {
                    class: RefusalClass::RollbackUnsafe,
                    message: format!(
                        "{}; the version sync cannot be made rollback-safe",
                        e.message
                    ),
                    restored: RestoreStatus::NothingToRestore,
                },
                anchor: None,
                rows: Vec::new(),
                log: Vec::new(),
            };
        }
    };

    let staged = match tx.stage() {
        Ok(s) => s,
        Err(e) => {
            let restored = tx.restore();
            return SyncReport {
                pkg,
                outcome: SyncOutcome::Refused {
                    class: RefusalClass::WriteFailed,
                    message: e.message,
                    restored,
                },
                anchor: None,
                rows: Vec::new(),
                log: Vec::new(),
            };
        }
    };
    if let Err(e) = apply_pkgver_version(&staged, recipe_dir, &repo.pkgver) {
        tx.discard_staged();
        return SyncReport {
            pkg,
            outcome: match e {
                PkgverPlanError::WriteFailed => SyncOutcome::Refused {
                    class: RefusalClass::WriteFailed,
                    message: "could not update pkgver".into(),
                    restored: RestoreStatus::NothingToRestore,
                },
                other => SyncOutcome::Unsupported {
                    message: other.to_string(),
                    class: other,
                    restored: RestoreStatus::NothingToRestore,
                },
            },
            anchor: None,
            rows: Vec::new(),
            log: Vec::new(),
        };
    }
    if let Err(e) = apply_release_metadata(&staged, &repo.pkgrel, &repo.epoch) {
        tx.discard_staged();
        return SyncReport {
            pkg,
            outcome: SyncOutcome::Refused {
                class: RefusalClass::WriteFailed,
                message: format!("could not update pkgrel/epoch: {e}"),
                restored: RestoreStatus::NothingToRestore,
            },
            anchor: None,
            rows: Vec::new(),
            log: Vec::new(),
        };
    }
    if let Err(e) = tx.publish() {
        let restored = tx.restore();
        return SyncReport {
            pkg,
            outcome: SyncOutcome::Refused {
                class: RefusalClass::WriteFailed,
                message: e.message,
                restored,
            },
            anchor: None,
            rows: Vec::new(),
            log: Vec::new(),
        };
    }

    let sources_after = match pkgbuild_array_checked(recipe_dir, "source") {
        Ok(s) => s.into_iter().map(SourceEntry::new).collect::<Vec<_>>(),
        Err(e) => {
            let restored = tx.restore();
            return SyncReport {
                pkg,
                outcome: SyncOutcome::Refused {
                    class: RefusalClass::EvalFailure,
                    message: format!("cannot evaluate the rewritten PKGBUILD source array; {e}"),
                    restored,
                },
                anchor: None,
                rows: Vec::new(),
                log: Vec::new(),
            };
        }
    };
    let unchanged_git_pin = sources_before
        .first()
        .zip(sources_after.first())
        .filter(|(old, new)| {
            old.vcs() == Some(VcsProtocol::Git) && new.vcs() == Some(VcsProtocol::Git)
        })
        .and_then(|(old, new)| {
            old.vcs_ref()
                .filter(|pin| new.vcs_ref().as_ref() == Some(pin))
        });
    if let Some((kind, _)) = unchanged_git_pin.filter(|_| pkgver_changed && !stock.is_empty()) {
        let restored = tx.restore();
        let cause = format!(
            "{pkg}: stock {repo_name} reports {}, but the primary Git {kind} is unchanged.",
            repo.pkgver
        );
        let outcome = if restored.ok() {
            SyncOutcome::Deferred {
                reason: DeferReason::AnchoringRefused,
                message: format!(
                    "{cause} Update and verify the recipe pin before syncing, or use --no-sync to build the staged version with its existing pin."
                ),
                restored,
            }
        } else {
            SyncOutcome::Refused {
                class: RefusalClass::RollbackUnsafe,
                message: format!(
                    "{cause} Restore the recipe from reviewed inputs and verify it before retrying."
                ),
                restored,
            }
        };
        return SyncReport {
            pkg,
            outcome,
            anchor: None,
            rows: Vec::new(),
            log: Vec::new(),
        };
    }

    // Clear stale source/build artifacts left over from the previous version.
    if let Err(e) = clear_build_artifacts(recipe_dir) {
        let restored = tx.restore();
        return SyncReport {
            pkg,
            outcome: SyncOutcome::Refused {
                class: RefusalClass::WriteFailed,
                message: format!(
                    "could not clear stale build artifacts after the version sync; {e}"
                ),
                restored,
            },
            anchor: None,
            rows: Vec::new(),
            log: Vec::new(),
        };
    }

    let moved_sources = diff_sources(&sources_before, &sources_after);

    let old = format!("{cur_pkgver}-{cur_pkgrel}");
    let new = format!("{}-{}", repo.pkgver, repo.pkgrel);
    let mut log = Vec::new();

    let (anchor, rows) = if moved_sources.is_empty() {
        // The committed sums still verify (the 26-of-28 literal-version
        // shape) but the committed .SRCINFO is stale truth the moment pkgver
        // moves — refresh it here.
        let srcinfo = refresh_package_srcinfo(recipe_dir);
        (
            None,
            vec![DispositionRow::VersionSynced {
                pkg: pkgbase.clone(),
                old: old.clone(),
                new: new.clone(),
                provider: provider.label(),
                srcinfo,
            }],
        )
    } else {
        let mut info = match RecipeInfo::read(recipe_dir) {
            Ok(i) => i,
            Err(e) => {
                let restored = tx.restore();
                return SyncReport {
                    pkg,
                    outcome: SyncOutcome::Refused {
                        class: RefusalClass::EvalFailure,
                        message: format!(
                            "cannot read the rewritten recipe for checksum anchoring; {e}"
                        ),
                        restored,
                    },
                    anchor: None,
                    rows: Vec::new(),
                    log,
                };
            }
        };
        if !stock.is_empty() {
            info.pkgnames = stock.to_vec();
            // Keep the original base as an anchor candidate for stock split
            // packages. The selected stock name is tried as an output alias.
            if !info.pkgnames.contains(&repo_name) {
                info.pkgnames.push(repo_name);
            }
        }
        let owner = provider.anchor_owner_label();
        let a = anchor_sums(&mut tx, &info, provider, &repo, &moved_sources, &owner);
        let anchor_restored = a.restored();
        match &a {
            AnchorOutcome::Anchored {
                anchored,
                refresh_only,
                published,
                pkgver,
                srcinfo,
            } => {
                log.extend(a.log_lines(&pkgbase, &owner));
                let rows = vec![
                    DispositionRow::VersionSynced {
                        pkg: pkgbase.clone(),
                        old: old.clone(),
                        new: new.clone(),
                        provider: provider.label(),
                        srcinfo: SrcinfoRefresh::Refreshed,
                    },
                    DispositionRow::ChecksumsRefreshed {
                        pkg: pkgbase.clone(),
                        ver: pkgver.clone(),
                        anchored: *anchored,
                        provider: format!("{owner} {published}"),
                        refresh_only: refresh_only.len(),
                        srcinfo: srcinfo.clone(),
                    },
                ];
                (Some(a), rows)
            }
            AnchorOutcome::RefreshOnly {
                files,
                published,
                pkgver,
                srcinfo,
            } => {
                log.extend(a.log_lines(&pkgbase, &owner));
                let rows = vec![
                    DispositionRow::VersionSynced {
                        pkg: pkgbase.clone(),
                        old: old.clone(),
                        new: new.clone(),
                        provider: provider.label(),
                        srcinfo: SrcinfoRefresh::Refreshed,
                    },
                    DispositionRow::ChecksumsRefreshed {
                        pkg: pkgbase.clone(),
                        ver: pkgver.clone(),
                        anchored: 0,
                        provider: format!("{owner} {published}"),
                        refresh_only: files.len(),
                        srcinfo: srcinfo.clone(),
                    },
                ];
                (Some(a), rows)
            }
            AnchorOutcome::Defer {
                reason, message, ..
            } => {
                log.extend(a.log_lines(&pkgbase, &owner));
                return SyncReport {
                    pkg,
                    outcome: SyncOutcome::Deferred {
                        reason: *reason,
                        message: message.clone(),
                        restored: anchor_restored.clone(),
                    },
                    anchor: Some(a),
                    rows: Vec::new(),
                    log,
                };
            }
            AnchorOutcome::IntegrityStop {
                file, want, got, ..
            } => {
                log.extend(a.log_lines(&pkgbase, &owner));
                return SyncReport {
                    pkg,
                    outcome: SyncOutcome::Refused {
                        class: RefusalClass::IntegrityStop,
                        message: format!(
                            "refusing to build — a source does not match the official Arch checksum: {file}: the published value is {want}, the fetched source hashes to {got}"
                        ),
                        restored: anchor_restored.clone(),
                    },
                    anchor: Some(a),
                    rows: Vec::new(),
                    log,
                };
            }
            AnchorOutcome::Refused { message, .. } => {
                log.extend(a.log_lines(&pkgbase, &owner));
                return SyncReport {
                    pkg,
                    outcome: SyncOutcome::Refused {
                        class: RefusalClass::IntegrityStop,
                        message: message.clone(),
                        restored: anchor_restored.clone(),
                    },
                    anchor: Some(a),
                    rows: Vec::new(),
                    log,
                };
            }
            AnchorOutcome::NothingToDo => {
                let srcinfo = refresh_package_srcinfo(recipe_dir);
                if srcinfo.failed() {
                    log.push(format!("{pkgbase}:{}", srcinfo.witness_suffix()));
                }
                let rows = if pkgver_changed {
                    vec![DispositionRow::VersionSynced {
                        pkg: pkgbase.clone(),
                        old: old.clone(),
                        new: new.clone(),
                        provider: provider.label(),
                        srcinfo,
                    }]
                } else {
                    Vec::new()
                };
                (None, rows)
            }
        }
    };

    tx.keep();
    SyncReport {
        pkg,
        outcome: if pkgver_changed {
            SyncOutcome::VersionMoved {
                old,
                new,
                moved_sources: moved_sources.iter().map(|e| e.0.clone()).collect(),
            }
        } else {
            SyncOutcome::ReleaseMoved { old, new }
        },
        anchor,
        rows,
        log,
    }
}

// ---------------------------------------------------------------------------
// Pass 2: the opted-in nvchecker path (AUR / GitHub / …)
// ---------------------------------------------------------------------------

/// The opted-in provider pass over one recipe. **Authorization is the
/// caller's**: this pass must only run for a record carrying the validated
/// `version-sync=nvchecker` topology tag — a `.nvchecker.toml` file alone is
/// REPORT-ONLY and never authorizes a query or a rewrite (`AGENTS.md`
/// rule 18, 2026-10-01).
///
/// Policy in the shape of the fish reference: GitHub resets `pkgrel` to 1
/// only when `pkgver` moves (a local pkgrel is retained at parity); AUR takes
/// `pkgrel`/`epoch` from the matching `.SRCINFO` on a new version and, at
/// equal pkgver, an upstream pkgrel may move forward but never lowers a local
/// revision; anything else keeps the local release metadata. A provider
/// outage or an AUR metadata race defers and restores — never inventing a
/// version.
pub fn sync_nvchecker(
    recipe_dir: &Path,
    provider: &dyn VersionProvider,
    policy: &SyncPolicy,
) -> SyncReport {
    let pkg = recipe_dir
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();

    let mut tx = match RecipeTransaction::begin(recipe_dir, &policy.repo_root) {
        Ok(t) => t,
        Err(e) => {
            return SyncReport {
                pkg,
                outcome: SyncOutcome::Refused {
                    class: RefusalClass::RollbackUnsafe,
                    message: format!("{}; version sync cannot be made rollback-safe", e.message),
                    restored: RestoreStatus::NothingToRestore,
                },
                anchor: None,
                rows: Vec::new(),
                log: Vec::new(),
            };
        }
    };

    let info0 = match RecipeInfo::read(recipe_dir) {
        Ok(i) => i,
        Err(e) => {
            return SyncReport {
                pkg,
                outcome: SyncOutcome::Refused {
                    class: RefusalClass::EvalFailure,
                    message: format!("cannot evaluate the recipe — {e}"),
                    restored: RestoreStatus::NothingToRestore,
                },
                anchor: None,
                rows: Vec::new(),
                log: Vec::new(),
            };
        }
    };
    let pkgbase = info0.pkgbase.clone();

    // A tracker section may be named for the recipe's topology id instead of
    // its pkgbase (pkgbase is flavor-derived for some recipes): pkgbase is
    // tried first, the dir name second.
    let mut keys = vec![pkgbase.clone()];
    if !keys.contains(&pkg) {
        keys.push(pkg.clone());
    }
    let mut resolved: Option<String> = None;
    let mut query_failure: Option<String> = None;
    // A missing optional provider TOOL is not an outage (I1-ivy-3): `nvchecker`
    // exit 127 read exactly like a genuine upstream failure, so an operator
    // could neither fix it (install the tool) nor drop the opt-in tag. Kept
    // apart from `query_failure` and spelled as the disclosure it is.
    let mut tool_missing: Option<String> = None;
    for k in &keys {
        match provider.query_name(k) {
            Ok(VersionAnswer::Found(v)) => {
                resolved = Some(v.pkgver);
                break;
            }
            Ok(VersionAnswer::UnknownName) => continue,
            Ok(VersionAnswer::QueryFailed(m))
            | Err(ProviderError::Invalid(m))
            | Err(ProviderError::Outage(m)) => {
                query_failure = Some(m);
                break;
            }
            Err(ProviderError::ToolMissing(m)) => {
                tool_missing = Some(m);
                break;
            }
            Err(ProviderError::Unsupported(m)) => {
                return SyncReport {
                    pkg,
                    outcome: SyncOutcome::Refused {
                        class: RefusalClass::UnsafeVersionText,
                        message: m,
                        restored: RestoreStatus::NothingToRestore,
                    },
                    anchor: None,
                    rows: Vec::new(),
                    log: Vec::new(),
                };
            }
        }
    }
    let Some(new_pkgver) = resolved else {
        let message = match (tool_missing, query_failure) {
            (Some(tool), _) => format!(
                "{tool} is not installed — install it, or drop the 'version-sync=nvchecker' tag to sync through the Arch provider instead"
            ),
            (None, Some(failure)) => {
                format!("nvchecker could not resolve a version ({failure})")
            }
            (None, None) => "nvchecker could not resolve a version (no version from the provider)"
                .to_string(),
        };
        return SyncReport {
            pkg,
            outcome: SyncOutcome::Deferred {
                reason: DeferReason::AnchoringRefused,
                message,
                restored: RestoreStatus::NothingToRestore,
            },
            anchor: None,
            rows: Vec::new(),
            log: Vec::new(),
        };
    };
    if !version_value_ok(VersionField::Pkgver, &new_pkgver) {
        return SyncReport {
            pkg,
            outcome: SyncOutcome::Refused {
                class: RefusalClass::UnsafeVersionText,
                message: format!("refusing unsupported upstream pkgver format '{new_pkgver}'"),
                restored: RestoreStatus::NothingToRestore,
            },
            anchor: None,
            rows: Vec::new(),
            log: Vec::new(),
        };
    }

    // AUR metadata is validated BEFORE the rewrite: a mismatch is a metadata
    // race (defer + restore semantics), never an anchor.
    let aur_meta = if provider.family() == ProviderFamily::Aur {
        match provider.release_metadata(&info0, &new_pkgver) {
            Ok(m) => Some(m),
            Err(ProviderError::Unsupported(m)) => {
                return SyncReport {
                    pkg,
                    outcome: SyncOutcome::Refused {
                        class: RefusalClass::UnsafeVersionText,
                        message: m,
                        restored: RestoreStatus::NothingToRestore,
                    },
                    anchor: None,
                    rows: Vec::new(),
                    log: Vec::new(),
                };
            }
            Err(e) => {
                return SyncReport {
                    pkg,
                    outcome: SyncOutcome::Deferred {
                        reason: DeferReason::AnchoringRefused,
                        message: format!("AUR metadata is unavailable or disagrees ({e})"),
                        restored: RestoreStatus::NothingToRestore,
                    },
                    anchor: None,
                    rows: Vec::new(),
                    log: Vec::new(),
                };
            }
        }
    } else {
        None
    };

    let cur_pkgver = info0.pkgver.clone();
    let cur_pkgrel = info0.pkgrel.clone();
    let cur_epoch = info0.epoch.clone();
    if !version_value_ok(VersionField::Pkgver, &cur_pkgver)
        || !version_value_ok(VersionField::Pkgrel, &cur_pkgrel)
        || !version_value_ok(VersionField::Epoch, &cur_epoch)
    {
        return SyncReport {
            pkg,
            outcome: SyncOutcome::Refused {
                class: RefusalClass::UnsafeVersionText,
                message: "the current PKGBUILD version metadata is invalid".into(),
                restored: RestoreStatus::NothingToRestore,
            },
            anchor: None,
            rows: Vec::new(),
            log: Vec::new(),
        };
    }
    // The nvchecker path cannot compare without vercmp (unlike the Arch
    // path's historical fallback): park instead of guessing an order.
    let Some(version_order) = vercmp(&cur_pkgver, &new_pkgver) else {
        return SyncReport {
            pkg,
            outcome: SyncOutcome::Deferred {
                reason: DeferReason::AnchoringRefused,
                message: "cannot compare versions because vercmp is missing".into(),
                restored: RestoreStatus::NothingToRestore,
            },
            anchor: None,
            rows: Vec::new(),
            log: Vec::new(),
        };
    };
    if version_order > 0 {
        return SyncReport::nochange(pkg, NoChangeReason::NeverDowngrade);
    }

    let mut new_pkgrel = cur_pkgrel.clone();
    let mut new_epoch = cur_epoch.clone();
    match provider.family() {
        ProviderFamily::Aur => {
            let meta = aur_meta.expect("AUR metadata was read above");
            if version_order < 0 {
                new_pkgrel = meta.pkgrel;
                new_epoch = meta.epoch;
            } else {
                // At equal pkgver an upstream pkgrel may move forward but
                // never lowers a local revision.
                if vercmp(&cur_pkgrel, &meta.pkgrel).unwrap_or(0) < 0 {
                    new_pkgrel = meta.pkgrel;
                }
                if vercmp(&cur_epoch, &meta.epoch).unwrap_or(0) < 0 {
                    new_epoch = meta.epoch;
                }
            }
        }
        ProviderFamily::Github => {
            if version_order < 0 {
                new_pkgrel = "1".to_string();
            }
        }
        _ => {}
    }

    let pkgbuild_text = match fs::read_to_string(recipe_dir.join("PKGBUILD")) {
        Ok(t) => t,
        Err(e) => {
            return SyncReport {
                pkg,
                outcome: SyncOutcome::Refused {
                    class: RefusalClass::EvalFailure,
                    message: format!("cannot read {}/PKGBUILD — {e}", recipe_dir.display()),
                    restored: RestoreStatus::NothingToRestore,
                },
                anchor: None,
                rows: Vec::new(),
                log: Vec::new(),
            };
        }
    };
    if !pkgbuild_text.lines().any(|l| l.starts_with("pkgver="))
        || !pkgbuild_text.lines().any(|l| l.starts_with("pkgrel="))
    {
        return SyncReport {
            pkg,
            outcome: SyncOutcome::Refused {
                class: RefusalClass::MissingLiteralFields,
                message: "PKGBUILD must define literal pkgver and pkgrel fields for version sync"
                    .into(),
                restored: RestoreStatus::NothingToRestore,
            },
            anchor: None,
            rows: Vec::new(),
            log: Vec::new(),
        };
    }

    let pkgver_changed = cur_pkgver != new_pkgver;
    let metadata_changed = pkgver_changed || cur_pkgrel != new_pkgrel || cur_epoch != new_epoch;
    if !metadata_changed {
        return SyncReport::nochange(pkg, NoChangeReason::MetadataCurrent);
    }

    let staged = match tx.stage() {
        Ok(s) => s,
        Err(e) => {
            let restored = tx.restore();
            return SyncReport {
                pkg,
                outcome: SyncOutcome::Refused {
                    class: RefusalClass::WriteFailed,
                    message: e.message,
                    restored,
                },
                anchor: None,
                rows: Vec::new(),
                log: Vec::new(),
            };
        }
    };
    if let Err(e) = apply_pkgver_version(&staged, recipe_dir, &new_pkgver) {
        tx.discard_staged();
        let restored = tx.restore();
        return SyncReport {
            pkg,
            outcome: match e {
                PkgverPlanError::WriteFailed => SyncOutcome::Refused {
                    class: RefusalClass::WriteFailed,
                    message: "could not update pkgver".into(),
                    restored,
                },
                other => SyncOutcome::Unsupported {
                    message: other.to_string(),
                    class: other,
                    restored,
                },
            },
            anchor: None,
            rows: Vec::new(),
            log: Vec::new(),
        };
    }
    if let Err(e) = apply_release_metadata(&staged, &new_pkgrel, &new_epoch) {
        tx.discard_staged();
        let restored = tx.restore();
        return SyncReport {
            pkg,
            outcome: SyncOutcome::Refused {
                class: RefusalClass::WriteFailed,
                message: format!("could not update pkgrel/epoch: {e}"),
                restored,
            },
            anchor: None,
            rows: Vec::new(),
            log: Vec::new(),
        };
    }
    if let Err(e) = tx.publish() {
        let restored = tx.restore();
        return SyncReport {
            pkg,
            outcome: SyncOutcome::Refused {
                class: RefusalClass::WriteFailed,
                message: e.message,
                restored,
            },
            anchor: None,
            rows: Vec::new(),
            log: Vec::new(),
        };
    }
    if let Err(e) = clear_build_artifacts(recipe_dir) {
        let restored = tx.restore();
        return SyncReport {
            pkg,
            outcome: SyncOutcome::Refused {
                class: RefusalClass::WriteFailed,
                message: format!("could not clear artifacts after version sync; {e}"),
                restored,
            },
            anchor: None,
            rows: Vec::new(),
            log: Vec::new(),
        };
    }

    let sources_after = match pkgbuild_array_checked(recipe_dir, "source") {
        Ok(s) => s.into_iter().map(SourceEntry::new).collect::<Vec<_>>(),
        Err(e) => {
            let restored = tx.restore();
            return SyncReport {
                pkg,
                outcome: SyncOutcome::Refused {
                    class: RefusalClass::EvalFailure,
                    message: format!("resolved pkgver cannot be evaluated by its PKGBUILD; {e}"),
                    restored,
                },
                anchor: None,
                rows: Vec::new(),
                log: Vec::new(),
            };
        }
    };

    // AUR coverage: the recipe must be a SUBSET of the provider's source list
    // before its checksums can anchor anything (2026-10-09 gcc-snapshot).
    let mut coverage_extras: Vec<String> = Vec::new();
    if provider.family() == ProviderFamily::Aur {
        match provider.check_coverage(&RecipeInfo {
            sources: sources_after.clone(),
            ..info0.clone()
        }) {
            Coverage::NotCovered { missing } => {
                let restored = tx.restore();
                return SyncReport {
                    pkg,
                    outcome: SyncOutcome::Deferred {
                        reason: DeferReason::AnchoringRefused,
                        message: format!(
                            "AUR .SRCINFO sources do not cover every source of the rewritten recipe (missing: {})",
                            missing.join(", ")
                        ),
                        restored,
                    },
                    anchor: None,
                    rows: Vec::new(),
                    log: Vec::new(),
                };
            }
            Coverage::Covered { extras } => coverage_extras = extras,
        }
    }

    let moved_sources = diff_sources(&info0.sources, &sources_after);
    let old = {
        let o = format!("{cur_pkgver}-{cur_pkgrel}");
        if cur_epoch != "0" {
            format!("{cur_epoch}:{o}")
        } else {
            o
        }
    };
    let new = {
        let n = format!("{new_pkgver}-{new_pkgrel}");
        if new_epoch != "0" {
            format!("{new_epoch}:{n}")
        } else {
            n
        }
    };
    let mut log = Vec::new();
    if !coverage_extras.is_empty() {
        log.push(format!(
            "  note: the provider .SRCINFO carries {} source(s) this recipe does not build: {}",
            coverage_extras.len(),
            coverage_extras.join(", ")
        ));
    }

    let owner = provider.anchor_owner_label();
    if moved_sources.is_empty() {
        // Metadata-only move: refresh the committed .SRCINFO and witness it.
        let srcinfo = refresh_package_srcinfo(recipe_dir);
        let rows = vec![DispositionRow::VersionSynced {
            pkg: pkgbase.clone(),
            old: old.clone(),
            new: new.clone(),
            provider: provider.label(),
            srcinfo,
        }];
        tx.keep();
        return SyncReport {
            pkg,
            outcome: if pkgver_changed {
                SyncOutcome::VersionMoved {
                    old,
                    new,
                    moved_sources: Vec::new(),
                }
            } else {
                SyncOutcome::ReleaseMoved { old, new }
            },
            anchor: None,
            rows,
            log,
        };
    }

    let info = match RecipeInfo::read(recipe_dir) {
        Ok(i) => i,
        Err(e) => {
            let restored = tx.restore();
            return SyncReport {
                pkg,
                outcome: SyncOutcome::Refused {
                    class: RefusalClass::EvalFailure,
                    message: format!("cannot read the rewritten recipe for anchoring; {e}"),
                    restored,
                },
                anchor: None,
                rows: Vec::new(),
                log,
            };
        }
    };
    let version = VersionFields {
        epoch: new_epoch.clone(),
        pkgver: new_pkgver.clone(),
        pkgrel: new_pkgrel.clone(),
    };
    let a = anchor_sums(&mut tx, &info, provider, &version, &moved_sources, &owner);
    let anchor_restored = a.restored();

    let finish =
        |rows: Vec<DispositionRow>, log: Vec<String>, anchor: Option<AnchorOutcome>| SyncReport {
            pkg: pkg.clone(),
            outcome: if pkgver_changed {
                SyncOutcome::VersionMoved {
                    old: old.clone(),
                    new: new.clone(),
                    moved_sources: moved_sources.iter().map(|e| e.0.clone()).collect(),
                }
            } else {
                SyncOutcome::ReleaseMoved {
                    old: old.clone(),
                    new: new.clone(),
                }
            },
            anchor,
            rows,
            log,
        };

    match &a {
        AnchorOutcome::Anchored {
            anchored,
            refresh_only,
            published,
            pkgver,
            srcinfo,
        } => {
            log.extend(a.log_lines(&pkgbase, &owner));
            let rows = vec![
                DispositionRow::VersionSynced {
                    pkg: pkgbase.clone(),
                    old: old.clone(),
                    new: new.clone(),
                    provider: provider.label(),
                    srcinfo: SrcinfoRefresh::Refreshed,
                },
                DispositionRow::ChecksumsRefreshed {
                    pkg: pkgbase.clone(),
                    ver: pkgver.clone(),
                    anchored: *anchored,
                    provider: format!("{owner} {published}"),
                    refresh_only: refresh_only.len(),
                    srcinfo: srcinfo.clone(),
                },
            ];
            tx.keep();
            finish(rows, log, Some(a))
        }
        AnchorOutcome::RefreshOnly {
            files,
            published,
            pkgver,
            srcinfo,
        } => {
            log.extend(a.log_lines(&pkgbase, &owner));
            let rows = vec![
                DispositionRow::VersionSynced {
                    pkg: pkgbase.clone(),
                    old: old.clone(),
                    new: new.clone(),
                    provider: provider.label(),
                    srcinfo: SrcinfoRefresh::Refreshed,
                },
                DispositionRow::ChecksumsRefreshed {
                    pkg: pkgbase.clone(),
                    ver: pkgver.clone(),
                    anchored: 0,
                    provider: format!("{owner} {published}"),
                    refresh_only: files.len(),
                    srcinfo: srcinfo.clone(),
                },
            ];
            tx.keep();
            finish(rows, log, Some(a))
        }
        AnchorOutcome::Defer {
            reason, message, ..
        } => {
            log.extend(a.log_lines(&pkgbase, &owner));
            let out = SyncReport {
                pkg,
                outcome: SyncOutcome::Deferred {
                    reason: *reason,
                    message: message.clone(),
                    restored: anchor_restored.clone(),
                },
                anchor: Some(a),
                rows: Vec::new(),
                log,
            };
            out
        }
        AnchorOutcome::IntegrityStop {
            file, want, got, ..
        } => {
            log.extend(a.log_lines(&pkgbase, &owner));
            SyncReport {
                pkg,
                outcome: SyncOutcome::Refused {
                    class: RefusalClass::IntegrityStop,
                    message: format!(
                        "a source does not match the published checksum: {file}: want {want}, got {got}"
                    ),
                    restored: anchor_restored.clone(),
                },
                anchor: Some(a),
                rows: Vec::new(),
                log,
            }
        }
        AnchorOutcome::Refused { message, .. } => {
            log.extend(a.log_lines(&pkgbase, &owner));
            SyncReport {
                pkg,
                outcome: SyncOutcome::Refused {
                    class: RefusalClass::IntegrityStop,
                    message: message.clone(),
                    restored: anchor_restored.clone(),
                },
                anchor: Some(a),
                rows: Vec::new(),
                log,
            }
        }
        AnchorOutcome::NothingToDo => {
            tx.keep();
            let srcinfo = refresh_package_srcinfo(recipe_dir);
            if srcinfo.failed() {
                log.push(format!("{pkgbase}:{}", srcinfo.witness_suffix()));
            }
            let rows = if pkgver_changed {
                vec![DispositionRow::VersionSynced {
                    pkg: pkgbase.clone(),
                    old: old.clone(),
                    new: new.clone(),
                    provider: provider.label(),
                    srcinfo,
                }]
            } else {
                Vec::new()
            };
            finish(rows, log, None)
        }
    }
}

/// Clear stale source/build artifacts after a version rewrite. Failure rolls
/// the recipe back — a leftover `src/` from the previous version would be
/// silently reused.
fn clear_build_artifacts(recipe_dir: &Path) -> std::io::Result<()> {
    for dir in ["src", "pkg", "build"] {
        let p = recipe_dir.join(dir);
        match fs::remove_dir_all(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Positional diff of the expanded `source=()` arrays around the rewrite —
/// staleness is a MOVED SOURCE, not a moved version (26 of the 28 stable
/// recipes pin the version inside their URLs, so nothing moves and the
/// committed sums stay valid). Returns the post-rewrite entries that differ.
fn diff_sources(before: &[SourceEntry], after: &[SourceEntry]) -> Vec<SourceEntry> {
    let count = before.len().max(after.len());
    let mut moved = Vec::new();
    for i in 0..count {
        let b = before.get(i);
        let a = after.get(i);
        if b != a {
            if let Some(a) = a {
                if !a.0.is_empty() {
                    moved.push(a.clone());
                }
            }
        }
    }
    moved
}
