//! Native Rust implementation of `tools/abi-need-check.sh` — the fatal
//! runtime-dependency check executed at transaction time.
//!
//! Uses in-process `std::thread::scope` parallelism (capped at
//! [`std::thread::available_parallelism`]) and `gsa_recipe::elf::dynamic_info`
//! with zero `readelf`/`awk`/`od`/`readlink`/`find` subprocesses.
//!
//! Subprocesses kept for contract/test compatibility:
//! * `ldconfig -p` — loaded lazily at most once per run.
//! * `pacman -Qoq <path>` — queried once per retained consumer path, with
//!   the local-DB file map as fallback.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};

use gsa_model::abi::ElfClass;
use gsa_recipe::elf::dynamic_info;
use sha2::{Digest, Sha256};

/// Configuration for a single `abi-need-check` run.
#[derive(Clone, Debug)]
pub struct NeedCheckConfig {
    pub quiet: bool,
    pub from_names: bool,
    pub exempt_absent: bool,
    pub file_install: bool,
    pub cache_dir: PathBuf,
    pub factcache_dir: Option<PathBuf>,
    pub abi_root: PathBuf,
    pub abi_localdb: PathBuf,
    pub exclusions: AbiExclusions,
    pub binpkg_index: PathBuf,
}

impl Default for NeedCheckConfig {
    fn default() -> Self {
        Self {
            quiet: false,
            from_names: false,
            exempt_absent: false,
            file_install: false,
            cache_dir: PathBuf::from("/var/cache/pacman/pkg"),
            factcache_dir: Some(PathBuf::from("/var/cache/gsa-abi-need-check")),
            abi_root: PathBuf::new(),
            abi_localdb: PathBuf::from("/var/lib/pacman"),
            exclusions: AbiExclusions::default(),
            binpkg_index: PathBuf::from("/var/lib/gsa/index/binpkg.jsonl"),
        }
    }
}

/// Extracted ELF and metadata facts for one package payload.
#[derive(Clone, Debug)]
pub struct PayloadFacts {
    pub pkgname: String,
    pub provides: Vec<String>,
    pub depends: Vec<String>,
    pub deps_known: bool,
    pub files: Vec<ElfFact>,
    pub links: Vec<LinkFact>,
    symlink_targets: HashMap<String, String>,
    pub pkg_root: Option<PathBuf>,
    /// Regular files and symlinks whose resolved target exists in the payload
    /// (used for in-memory archive `$ORIGIN` resolution in `host_resolves`).
    pub resolved_payload_paths: HashSet<String>,
    /// All relative file/symlink paths inside a payload including dangling
    /// symlinks (used for `own_family` checks).
    pub all_payload_paths: HashSet<String>,
}

/// One ELF regular file inside a payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElfFact {
    pub relpath: String,
    pub class: ElfClass,
    pub runpath: Option<String>,
    pub soname: Option<String>,
    pub needed: Vec<String>,
}

/// One payload symlink that resolves to an ELF regular file inside the payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkFact {
    pub relpath: String,
    pub class: Option<ElfClass>,
}

/// Result of a complete `abi-need-check` run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NeedCheckReport {
    pub findings: usize,
    pub lines: Vec<String>,
    pub stderr_lines: Vec<String>,
    pub exit_code: i32,
}

/// Transaction-wide shipped surface across all scanned payloads.
#[derive(Clone, Debug, Default)]
pub struct TxSurface {
    pub tx_sonames: HashSet<String>,
    pub tx_provides: Vec<String>,
    pub pkgnames: HashSet<String>,
}

struct LdCacheData {
    by_name: HashMap<String, Vec<(String, PathBuf)>>,
    stems: HashSet<String>,
}

#[derive(Default)]
struct LdCache {
    data: OnceLock<LdCacheData>,
}

impl LdCache {
    fn get(&self) -> &LdCacheData {
        self.data.get_or_init(load_ld_cache)
    }

    fn stem_present(&self, stem: &str) -> bool {
        self.get().stems.contains(stem)
    }
}

const ARCHIVE_EXTS: &[&str] = &[
    ".pkg.tar.zst",
    ".pkg.tar.xz",
    ".pkg.tar.gz",
    ".pkg.tar.bz2",
    ".pkg.tar.lrz",
    ".pkg.tar.lzo",
    ".pkg.tar.Z",
];

const METADATA_NAMES: &[&str] = &[".PKGINFO", ".BUILDINFO", ".MTREE", ".CHANGELOG"];

const DROP_SCAN_ROOTS: &[&str] = &[
    "usr/bin",
    "usr/sbin",
    "usr/lib",
    "usr/lib32",
    "usr/lib64",
    "usr/libexec",
    "opt",
    "usr/local",
];

const US: char = '\x1f';
const RS: char = '\x1e';

/// Return true for kernel/firmware packages with no userspace `DT_NEEDED` surface.
pub fn kernel_class(name: &str) -> bool {
    if name.ends_with("-headers") || name.ends_with("-src") || name.ends_with("-dkms") {
        return false;
    }
    if matches!(
        name,
        "linux"
            | "linux-cachyos"
            | "linux-cachyos-lts"
            | "linux-cachyos-bore-lto"
            | "linux-cachyos-bore-lto-dbg"
    ) {
        return true;
    }
    name.ends_with("-firmware")
}

use gsa_model::abi_exclusions::{soname_stem_trim, AbiExclusions};

/// Detect whether the transaction behind this hook invocation is a local file
/// install (`pacman -U` or `pacman --upgrade`) by walking `/proc/<pid>/cmdline`.
pub fn file_install_txn() -> bool {
    let mut pid = libc_getppid();
    for _ in 0..16 {
        if pid <= 1 {
            return false;
        }
        let cmdline_path = format!("/proc/{pid}/cmdline");
        if let Ok(bytes) = fs::read(&cmdline_path) {
            let argv: Vec<&[u8]> = bytes.split(|&b| b == 0).filter(|s| !s.is_empty()).collect();
            if let Some(first) = argv.first() {
                let exe = first.rsplit(|&b| b == b'/').next().unwrap_or(first);
                if exe == b"pacman" {
                    for arg in &argv[1..] {
                        if *arg == b"--" {
                            break;
                        }
                        if *arg == b"--upgrade" {
                            return true;
                        }
                        if arg.starts_with(b"--") {
                            continue;
                        }
                        if arg.starts_with(b"-") && arg.contains(&b'U') {
                            return true;
                        }
                    }
                    return false;
                }
            }
        } else {
            return false;
        }
        let status_path = format!("/proc/{pid}/status");
        let Ok(status) = fs::read_to_string(&status_path) else {
            return false;
        };
        let mut next_pid = None;
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("PPid:") {
                next_pid = rest.trim().parse::<u32>().ok();
                break;
            }
        }
        match next_pid {
            Some(p) => pid = p,
            None => return false,
        }
    }
    false
}

fn libc_getppid() -> u32 {
    if let Ok(status) = fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("PPid:") {
                if let Ok(pid) = rest.trim().parse::<u32>() {
                    return pid;
                }
            }
        }
    }
    0
}

struct CachedArchive {
    path: PathBuf,
    mtime: std::time::SystemTime,
    ambiguous: bool,
}

/// Keep the newest archive per requested package name, with directory order
/// breaking mtime ties as before.
fn cached_archives<'a>(cache_dir: &Path, targets: &'a [String]) -> HashMap<&'a str, CachedArchive> {
    let names: HashSet<_> = targets.iter().map(String::as_str).collect();
    let mut archives: HashMap<&str, CachedArchive> = HashMap::new();
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return archives;
    };
    for entry in entries.flatten() {
        let filename = entry.file_name();
        let Some(stem) = filename.to_str().and_then(|filename| {
            ARCHIVE_EXTS
                .iter()
                .find_map(|ext| filename.strip_suffix(ext))
        }) else {
            continue;
        };
        let mut parts = stem.rsplitn(4, '-');
        let (Some(arch), Some(rel), Some(ver), Some(name)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if arch.is_empty() || rel.is_empty() || ver.is_empty() || name.is_empty() {
            continue;
        }
        let Some(&name) = names.get(name) else {
            continue;
        };
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        archives
            .entry(name)
            .and_modify(|archive| {
                archive.ambiguous = true;
                if mtime > archive.mtime {
                    archive.mtime = mtime;
                    archive.path = path.clone();
                }
            })
            .or_insert(CachedArchive {
                path,
                mtime,
                ambiguous: false,
            });
    }
    archives
}

fn max_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .max(1)
}

/// Run the full 3-phase `abi-need-check` pipeline.
pub fn run_need_check(config: &NeedCheckConfig, targets: &[String]) -> NeedCheckReport {
    let mut lines = Vec::new();
    let mut stderr_lines = Vec::new();

    let resolved_targets: Vec<PathBuf> = if config.from_names {
        let mut out = Vec::new();
        let mut archives = None;
        for name in targets {
            if name.is_empty() {
                continue;
            }
            if config.file_install {
                if !config.quiet {
                    lines.push(format!(
                        "abi-need-check: {name}: skipped (local file install — the engine gates its own installs)"
                    ));
                }
                continue;
            }
            if kernel_class(name) {
                if !config.quiet {
                    lines.push(format!(
                        "abi-need-check: {name}: skipped (kernel-class payload — no userspace ABI surface)"
                    ));
                }
                continue;
            }
            match archives
                .get_or_insert_with(|| cached_archives(&config.cache_dir, targets))
                .get(name.as_str())
            {
                Some(archive) => {
                    if archive.ambiguous {
                        let selected = archive
                            .path
                            .file_name()
                            .unwrap_or(archive.path.as_os_str())
                            .to_string_lossy();
                        stderr_lines.push(format!(
                            "warning: abi-need-check: {name}: multiple cached archives; checking {selected} (pacman supplied no version)"
                        ));
                    }
                    out.push(archive.path.clone());
                }
                None => {
                    lines.push(format!(
                        "warning: abi-need-check: {name}: skipped (no cached archive; transaction coverage incomplete)"
                    ));
                }
            }
        }
        if out.is_empty() {
            return NeedCheckReport {
                findings: 0,
                lines,
                stderr_lines,
                exit_code: 0,
            };
        }
        out
    } else {
        if targets.is_empty() {
            stderr_lines.push(
                "abi-need-check: no inputs — pass archives, package roots, or --from-names"
                    .to_string(),
            );
            return NeedCheckReport {
                findings: 0,
                lines,
                stderr_lines,
                exit_code: 2,
            };
        }
        let mut out = Vec::with_capacity(targets.len());
        for t in targets {
            let p = PathBuf::from(t);
            if p.is_dir() || p.is_file() {
                out.push(p);
            } else {
                stderr_lines.push(format!("abi-need-check: no such input: {t}"));
                return NeedCheckReport {
                    findings: 0,
                    lines,
                    stderr_lines,
                    exit_code: 2,
                };
            }
        }
        out
    };

    // Check factcache writability once.
    let factcache_dir = config.factcache_dir.as_ref().and_then(|d| {
        if fs::create_dir_all(d).is_ok() && is_dir_writable(d) {
            Some(d.clone())
        } else {
            None
        }
    });

    // Phase 1: acquire payload facts in parallel across targets.
    let phase1_results = parallel_map(&resolved_targets, |target| {
        if target.is_dir() {
            Ok(scan_dir_payload(target))
        } else {
            scan_archive_payload(target, factcache_dir.as_deref())
        }
    });

    let mut payloads: Vec<PayloadFacts> = Vec::new();
    for (target, res) in resolved_targets.iter().zip(phase1_results) {
        match res {
            Ok(facts) => payloads.push(facts),
            Err(()) => {
                let name = target
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("unknown");
                stderr_lines.push(format!("warning: abi-need-check: {name}: skipped (not extractable; transaction coverage incomplete)"));
            }
        }
    }

    if !config.from_names && payloads.is_empty() {
        stderr_lines.push("abi-need-check: no input could be scanned".to_string());
        return NeedCheckReport {
            findings: 0,
            lines,
            stderr_lines,
            exit_code: 2,
        };
    }

    // Build immutable TxSurface.
    let surface = build_tx_surface(&payloads);
    let ld_cache = LdCache::default();
    let host_memo: Mutex<HashMap<(String, ElfClass), bool>> = Mutex::new(HashMap::new());

    let local = (config.from_names && !surface.pkgnames.is_empty())
        .then(|| LocalCensus::read(&config.abi_localdb, &surface.pkgnames));
    let (world, evidence_errors) = if let Some(local) = &local {
        let (world, errors) = TransactionWorld::read(config, &payloads, &ld_cache, local);
        (Some(world), errors)
    } else {
        (None, Vec::new())
    };

    // Phase 2: resolve DT_NEEDED in parallel per package.
    let phase2_results = parallel_map(&payloads, |facts| {
        check_payload(
            facts,
            config,
            &surface,
            &ld_cache,
            &host_memo,
            world.as_ref(),
        )
    });

    let mut findings = 0usize;
    let mut missing_stems: BTreeSet<String> = BTreeSet::new();
    let mut clean_lines: Vec<String> = Vec::new();

    for res in phase2_results {
        lines.extend(res.fatal_lines);
        stderr_lines.extend(res.optional_lines);
        findings += res.pkg_findings;
        missing_stems.extend(res.missing_stems);
        if let Some(clean) = res.clean_line {
            clean_lines.push(clean);
        }
    }

    findings += evidence_errors.len();
    lines.extend(evidence_errors);

    // Phase 3: warn about retained consumers of links the transaction removes.
    if let (Some(world), Some(local)) = (&world, &local) {
        let warnings = run_drop_scan(config, &surface, world, local);
        if !warnings.is_empty() {
            clean_lines.clear();
            lines.extend(warnings);
        }
    }

    if findings > 0 {
        if let Some(owned) = report_owned_providers(&config.binpkg_index, &missing_stems) {
            lines.push(format!(
                "abi-need-check: gsa-owned provider behind: {owned}"
            ));
        }
        NeedCheckReport {
            findings,
            lines,
            stderr_lines,
            exit_code: 1,
        }
    } else {
        lines.extend(clean_lines);
        NeedCheckReport {
            findings: 0,
            lines,
            stderr_lines,
            exit_code: 0,
        }
    }
}

fn is_dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".probe.{}", std::process::id()));
    if fs::write(&probe, b"").is_ok() {
        let _ = fs::remove_file(&probe);
        true
    } else {
        false
    }
}

fn parallel_map<T, R, F>(items: &[T], f: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync,
{
    if items.is_empty() {
        return Vec::new();
    }
    let nthreads = max_threads().min(items.len());
    if nthreads <= 1 {
        return items.iter().map(f).collect();
    }
    let chunk_size = items.len().div_ceil(nthreads);
    let mut results: Vec<Vec<R>> = Vec::new();
    std::thread::scope(|s| {
        let mut handles = Vec::new();
        for chunk in items.chunks(chunk_size) {
            let f_ref = &f;
            handles.push(s.spawn(move || chunk.iter().map(f_ref).collect::<Vec<R>>()));
        }
        for h in handles {
            results.push(h.join().expect("abi-need-check worker panicked"));
        }
    });
    results.into_iter().flatten().collect()
}

fn build_tx_surface(payloads: &[PayloadFacts]) -> TxSurface {
    let mut surface = TxSurface::default();
    for facts in payloads {
        surface.pkgnames.insert(facts.pkgname.clone());
        for prov in &facts.provides {
            surface.tx_provides.push(prov.clone());
        }
        for file in &facts.files {
            if let Some(son) = &file.soname {
                if !son.is_empty() {
                    surface.tx_sonames.insert(son.clone());
                }
            }
            let base = basename(&file.relpath).to_string();
            let abs = format!("/{}", file.relpath);
            surface.tx_sonames.insert(base.clone());
            surface.tx_sonames.insert(abs.clone());
        }
        for link in &facts.links {
            let base = basename(&link.relpath).to_string();
            let abs = format!("/{}", link.relpath);
            surface.tx_sonames.insert(base.clone());
            surface.tx_sonames.insert(abs.clone());
        }
    }
    surface
}

// ── Phase 1: Payload fact extraction ────────────────────────────────────

fn parse_pkginfo_bytes(bytes: &[u8]) -> (Option<String>, Vec<String>, Vec<String>) {
    let text = String::from_utf8_lossy(bytes);
    let mut pkgname = None;
    let mut provides = Vec::new();
    let mut depends = Vec::new();
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("pkgname = ") {
            if pkgname.is_none() && !v.trim().is_empty() {
                pkgname = Some(v.trim().to_string());
            }
        } else if let Some(v) = line.strip_prefix("provides = ") {
            let name = v.split('=').next().unwrap_or("").trim();
            if !name.is_empty() {
                provides.push(name.to_string());
            }
        } else if let Some(v) = line.strip_prefix("depends = ") {
            let dep = normalize_dep(v);
            if !dep.is_empty() {
                depends.push(dep);
            }
        }
    }
    (pkgname, provides, depends)
}

fn normalize_dep(raw: &str) -> String {
    let left = raw
        .split(['<', '>', '='])
        .next()
        .unwrap_or("")
        .split(',')
        .next()
        .unwrap_or("");
    left.chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn file_starts_with_elf_magic(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).is_ok() && &magic == b"\x7fELF"
}

fn read_file_elf_class(path: &Path) -> Option<ElfClass> {
    let mut f = File::open(path).ok()?;
    let mut hdr = [0u8; 5];
    f.read_exact(&mut hdr).ok()?;
    if &hdr[..4] != b"\x7fELF" {
        return None;
    }
    match hdr[4] {
        1 => Some(ElfClass::X32),
        2 => Some(ElfClass::X64),
        _ => None,
    }
}

fn scan_dir_payload(root: &Path) -> PayloadFacts {
    let pkginfo_path = root.join(".PKGINFO");
    let (pkg_from_info, provides, depends, deps_known) = match fs::read(&pkginfo_path) {
        Ok(bytes) => {
            let (name, prov, deps) = parse_pkginfo_bytes(&bytes);
            (name, prov, deps, true)
        }
        Err(_) => (None, Vec::new(), Vec::new(), false),
    };
    let pkgname = pkg_from_info.unwrap_or_else(|| {
        root.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string()
    });

    let mut reg_files = Vec::new();
    let mut symlinks = Vec::new();
    walk_dir_entries(root, root, &mut reg_files, &mut symlinks);

    let mut files = Vec::new();
    let mut elf_cls_map: HashMap<String, ElfClass> = HashMap::new();
    let mut resolved_payload_paths = HashSet::new();
    let mut all_payload_paths = HashSet::new();

    for (rel, full) in reg_files {
        resolved_payload_paths.insert(rel.clone());
        all_payload_paths.insert(rel.clone());
        if !file_starts_with_elf_magic(&full) {
            continue;
        }
        let Ok(bytes) = fs::read(&full) else {
            continue;
        };
        let Some(info) = dynamic_info(&bytes) else {
            continue;
        };
        elf_cls_map.insert(rel.clone(), info.class);
        files.push(ElfFact {
            relpath: rel,
            class: info.class,
            runpath: info.runpath,
            soname: info.soname,
            needed: info.needed,
        });
    }

    let canon_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut links = Vec::new();
    for (rel, full) in symlinks {
        all_payload_paths.insert(rel.clone());
        let Ok(target) = fs::canonicalize(&full) else {
            continue;
        };
        let Ok(target_rel) = target.strip_prefix(&canon_root) else {
            continue;
        };
        resolved_payload_paths.insert(rel.clone());
        let target_rel_str = target_rel.to_string_lossy().into_owned();
        if let Some(&cls) = elf_cls_map.get(&target_rel_str) {
            links.push(LinkFact {
                relpath: rel,
                class: Some(cls),
            });
        }
    }

    PayloadFacts {
        pkgname,
        provides,
        depends,
        deps_known,
        files,
        links,
        symlink_targets: HashMap::new(),
        pkg_root: Some(root.to_path_buf()),
        resolved_payload_paths,
        all_payload_paths,
    }
}

fn walk_dir_entries(
    root: &Path,
    dir: &Path,
    reg_files: &mut Vec<(String, PathBuf)>,
    symlinks: &mut Vec<(String, PathBuf)>,
) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().into_owned();
        if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
            if METADATA_NAMES.contains(&name) {
                continue;
            }
        }
        if ft.is_dir() {
            walk_dir_entries(root, &path, reg_files, symlinks);
        } else if ft.is_symlink() {
            symlinks.push((rel_str, path));
        } else if ft.is_file() {
            reg_files.push((rel_str, path));
        }
    }
}

fn sha256_file(path: &Path) -> Result<String, ()> {
    let mut f = File::open(path).map_err(|_| ())?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = f.read(&mut buf).map_err(|_| ())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(hex, "{b:02x}");
    }
    Ok(hex)
}

fn is_zstd_file(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).is_ok() && magic == [0x28, 0xb5, 0x2f, 0xfd]
}

fn is_uncompressed_tar(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 262];
    let n = f.read(&mut buf).unwrap_or(0);
    n >= 262 && &buf[257..262] == b"ustar"
}

static FACTCACHE_SEQ: AtomicU64 = AtomicU64::new(0);

fn read_up_to<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

struct ChildReader {
    child: Child,
    stdout: Option<ChildStdout>,
}

impl Read for ChildReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(stdout) = &mut self.stdout else {
            return Ok(0);
        };
        let n = stdout.read(buf)?;
        if n == 0 {
            self.stdout.take();
            let status = self.child.wait()?;
            if !status.success() {
                return Err(io::Error::other(format!(
                    "decompressor exited with {status}"
                )));
            }
        }
        Ok(n)
    }
}

impl Drop for ChildReader {
    fn drop(&mut self) {
        if self.stdout.take().is_some() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn open_archive_reader(path: &Path) -> Result<Box<dyn Read>, ()> {
    if is_zstd_file(path) {
        let f = File::open(path).map_err(|_| ())?;
        return Ok(Box::new(
            zstd::stream::read::Decoder::new(f).map_err(|_| ())?,
        ));
    }
    if is_uncompressed_tar(path) {
        let f = File::open(path).map_err(|_| ())?;
        return Ok(Box::new(f));
    }
    let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let mut cmd = if fname.ends_with(".pkg.tar.xz") {
        let mut c = Command::new("xz");
        c.arg("-dc").arg(path);
        c
    } else if fname.ends_with(".pkg.tar.gz") || fname.ends_with(".pkg.tar.Z") {
        let mut c = Command::new("gzip");
        c.arg("-dc").arg(path);
        c
    } else if fname.ends_with(".pkg.tar.bz2") {
        let mut c = Command::new("bzip2");
        c.arg("-dc").arg(path);
        c
    } else if fname.ends_with(".pkg.tar.lrz") {
        let mut c = Command::new("lrzip");
        c.args(["-d", "-q", "-o", "-"]).arg(path);
        c
    } else if fname.ends_with(".pkg.tar.lzo") {
        let mut c = Command::new("lzop");
        c.arg("-dc").arg(path);
        c
    } else {
        return Err(());
    };
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| ())?;
    let stdout = child.stdout.take().ok_or(())?;
    Ok(Box::new(ChildReader {
        child,
        stdout: Some(stdout),
    }))
}

fn normalize_relpath(raw: &str) -> String {
    let mut s = raw;
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    while let Some(rest) = s.strip_prefix('/') {
        s = rest;
    }
    s.to_string()
}

fn lexical_normalize_rel(raw: &str) -> Option<String> {
    let mut stack: Vec<&str> = Vec::new();
    for comp in Path::new(raw).components() {
        match comp {
            Component::CurDir | Component::RootDir => {}
            Component::ParentDir => {
                stack.pop()?;
            }
            Component::Normal(s) => {
                stack.push(s.to_str()?);
            }
            Component::Prefix(_) => return None,
        }
    }
    if stack.is_empty() {
        Some(String::new())
    } else {
        Some(stack.join("/"))
    }
}

fn lexical_normalize_abs(raw: &str) -> String {
    let mut stack: Vec<String> = Vec::new();
    for comp in Path::new(raw).components() {
        match comp {
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
            Component::ParentDir => {
                stack.pop();
            }
            Component::Normal(s) => {
                stack.push(s.to_string_lossy().into_owned());
            }
        }
    }
    format!("/{}", stack.join("/"))
}

fn resolve_archive_symlink(link_rel: &str, target: &str) -> Option<String> {
    let mut stack: Vec<&str> = if target.starts_with('/') {
        // Absolute symlinks pointing inside the package root cannot be
        // distinguished from host paths in general; only treat relative links
        // and root-relative links consistently.
        return None;
    } else {
        match link_rel.rsplit_once('/') {
            Some((parent, _)) => parent.split('/').filter(|c| !c.is_empty()).collect(),
            None => Vec::new(),
        }
    };
    for comp in Path::new(target).components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                stack.pop()?;
            }
            Component::Normal(s) => {
                stack.push(s.to_str()?);
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if stack.is_empty() {
        None
    } else {
        Some(stack.join("/"))
    }
}

fn read_pkginfo_from_archive(path: &Path) -> Option<(Option<String>, Vec<String>, Vec<String>)> {
    let reader = open_archive_reader(path).ok()?;
    let mut archive = tar::Archive::new(reader);
    for entry in archive.entries().ok()? {
        let mut entry = entry.ok()?;
        let p = entry.path().ok()?;
        let rel = normalize_relpath(&p.to_string_lossy());
        if rel == ".PKGINFO" {
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).ok()?;
            return Some(parse_pkginfo_bytes(&bytes));
        }
    }
    None
}

fn scan_archive_payload(path: &Path, factcache_dir: Option<&Path>) -> Result<PayloadFacts, ()> {
    let sha = sha256_file(path)?;
    if let Some(cache_dir) = factcache_dir {
        let cache_file = cache_dir.join(format!("{sha}.facts"));
        if let Some(mut facts) = read_factcache(&cache_file, &sha) {
            if let Some((_, _, deps)) = read_pkginfo_from_archive(path) {
                facts.depends = deps;
                facts.deps_known = true;
            }
            return Ok(facts);
        }
    }

    let reader = open_archive_reader(path)?;

    let mut archive = tar::Archive::new(reader);
    let mut pkg_from_info: Option<String> = None;
    let mut provides: Vec<String> = Vec::new();
    let mut depends: Vec<String> = Vec::new();
    let mut deps_known = false;
    let mut files: Vec<ElfFact> = Vec::new();
    let mut elf_facts_by_rel: HashMap<String, usize> = HashMap::new();
    let mut elf_cls_map: HashMap<String, ElfClass> = HashMap::new();
    let mut raw_links: Vec<(String, String)> = Vec::new();
    let mut raw_hard_links: Vec<(String, String)> = Vec::new();
    let mut reg_payload_paths: HashSet<String> = HashSet::new();
    let mut all_payload_paths: HashSet<String> = HashSet::new();

    let entries = archive.entries().map_err(|_| ())?;
    for entry in entries {
        let mut entry = entry.map_err(|_| ())?;
        let etype = entry.header().entry_type();
        let rel = normalize_relpath(&entry.path().map_err(|_| ())?.to_string_lossy());
        if rel.is_empty() {
            continue;
        }
        if rel == ".PKGINFO" {
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).map_err(|_| ())?;
            let (name, prov, deps) = parse_pkginfo_bytes(&bytes);
            pkg_from_info = name;
            provides = prov;
            depends = deps;
            deps_known = true;
            continue;
        }
        if METADATA_NAMES.contains(&basename(&rel)) {
            continue;
        }
        if etype.is_symlink() {
            all_payload_paths.insert(rel.clone());
            if let Ok(Some(target)) = entry.link_name() {
                raw_links.push((rel, target.to_string_lossy().into_owned()));
            }
        } else if etype.is_hard_link() {
            all_payload_paths.insert(rel.clone());
            if let Ok(Some(target)) = entry.link_name() {
                let target_rel = normalize_relpath(&target.to_string_lossy());
                if !target_rel.is_empty() {
                    raw_hard_links.push((rel, target_rel));
                }
            }
        } else if etype.is_file() {
            reg_payload_paths.insert(rel.clone());
            all_payload_paths.insert(rel.clone());
            let mut magic = [0u8; 4];
            match read_up_to(&mut entry, &mut magic) {
                Ok(4) if &magic == b"\x7fELF" => {
                    let mut bytes = Vec::new();
                    bytes.extend_from_slice(&magic);
                    entry.read_to_end(&mut bytes).map_err(|_| ())?;
                    if let Some(info) = dynamic_info(&bytes) {
                        elf_cls_map.insert(rel.clone(), info.class);
                        let idx = files.len();
                        files.push(ElfFact {
                            relpath: rel.clone(),
                            class: info.class,
                            runpath: info.runpath,
                            soname: info.soname,
                            needed: info.needed,
                        });
                        elf_facts_by_rel.insert(rel, idx);
                    }
                }
                Ok(_) => {}
                Err(_) => return Err(()),
            }
        }
    }

    // Resolve tar hard links against already-scanned regular files.
    for (rel, target_rel) in &raw_hard_links {
        if reg_payload_paths.contains(target_rel) {
            reg_payload_paths.insert(rel.clone());
        }
        if let Some(&idx) = elf_facts_by_rel.get(target_rel) {
            let mut fact = files[idx].clone();
            fact.relpath = rel.clone();
            let cls = fact.class;
            let new_idx = files.len();
            files.push(fact);
            elf_facts_by_rel.insert(rel.clone(), new_idx);
            elf_cls_map.insert(rel.clone(), cls);
        }
    }

    // Resolve symlink chains purely in memory against the archive's own set.
    let link_map: HashMap<&str, &str> = raw_links
        .iter()
        .map(|(r, t)| (r.as_str(), t.as_str()))
        .collect();
    let mut resolved_payload_paths = reg_payload_paths.clone();
    let mut links = Vec::new();
    for (rel, target) in &raw_links {
        let mut cur = resolve_archive_symlink(rel, target);
        for _ in 0..8 {
            let Some(ref cand) = cur else { break };
            if let Some(&cls) = elf_cls_map.get(cand) {
                resolved_payload_paths.insert(rel.clone());
                links.push(LinkFact {
                    relpath: rel.clone(),
                    class: Some(cls),
                });
                break;
            }
            if reg_payload_paths.contains(cand) {
                resolved_payload_paths.insert(rel.clone());
                break;
            }
            if let Some(&next_target) = link_map.get(cand.as_str()) {
                cur = resolve_archive_symlink(cand, next_target);
            } else {
                break;
            }
        }
    }

    let pkgname = pkg_from_info.unwrap_or_else(|| {
        path.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string()
    });

    let symlink_targets = raw_links.into_iter().collect();
    let facts = PayloadFacts {
        pkgname,
        provides,
        depends,
        deps_known,
        files,
        links,
        symlink_targets,
        pkg_root: None,
        resolved_payload_paths,
        all_payload_paths,
    };

    if let Some(cache_dir) = factcache_dir {
        let _ = write_factcache(cache_dir, &sha, &facts);
    }

    Ok(facts)
}

fn format_elf_class(cls: ElfClass) -> &'static str {
    match cls {
        ElfClass::X64 => "ELF64",
        ElfClass::X32 => "ELF32",
    }
}

fn parse_elf_class(s: &str) -> Option<ElfClass> {
    match s {
        "ELF64" => Some(ElfClass::X64),
        "ELF32" => Some(ElfClass::X32),
        _ => None,
    }
}

fn read_factcache(path: &Path, sha: &str) -> Option<PayloadFacts> {
    let text = fs::read_to_string(path).ok()?;
    let mut lines = text.lines();
    let header = lines.next()?;
    if header != format!("# gsa-abi-need-check facts v4 {sha}") {
        return None;
    }
    let mut pkgname = String::new();
    let mut provides = Vec::new();
    let mut files = Vec::new();
    let mut links = Vec::new();
    let mut symlink_targets = HashMap::new();
    let mut resolved_payload_paths = HashSet::new();
    let mut all_payload_paths = HashSet::new();

    for line in lines {
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split(US);
        match parts.next()? {
            "pkg" => {
                if pkgname.is_empty() {
                    pkgname = parts.next().unwrap_or("").to_string();
                }
            }
            "prov" => {
                let p = parts.next().unwrap_or("");
                if !p.is_empty() {
                    provides.push(p.to_string());
                }
            }
            "file" => {
                let relpath = parts.next().unwrap_or("").to_string();
                let class_s = parts.next().unwrap_or("");
                let runpath_s = parts.next().unwrap_or("");
                let soname_s = parts.next().unwrap_or("");
                let needed_s = parts.next().unwrap_or("");
                let Some(class) = parse_elf_class(class_s) else {
                    continue;
                };
                resolved_payload_paths.insert(relpath.clone());
                all_payload_paths.insert(relpath.clone());
                let runpath = if runpath_s.is_empty() {
                    None
                } else {
                    Some(runpath_s.to_string())
                };
                let soname = if soname_s.is_empty() {
                    None
                } else {
                    Some(soname_s.to_string())
                };
                let needed: Vec<String> = needed_s
                    .split(RS)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .collect();
                files.push(ElfFact {
                    relpath,
                    class,
                    runpath,
                    soname,
                    needed,
                });
            }
            "link" => {
                let relpath = parts.next().unwrap_or("").to_string();
                let class = parts.next().and_then(parse_elf_class);
                resolved_payload_paths.insert(relpath.clone());
                all_payload_paths.insert(relpath.clone());
                links.push(LinkFact { relpath, class });
            }
            "reg" => {
                let relpath = parts.next().unwrap_or("").to_string();
                if !relpath.is_empty() {
                    resolved_payload_paths.insert(relpath.clone());
                    all_payload_paths.insert(relpath);
                }
            }
            "target" => {
                symlink_targets.insert(parts.next()?.to_string(), parts.next()?.to_string());
            }
            "sym" => {
                let relpath = parts.next().unwrap_or("").to_string();
                if !relpath.is_empty() {
                    all_payload_paths.insert(relpath);
                }
            }
            _ => {}
        }
    }

    if pkgname.is_empty() {
        return None;
    }

    Some(PayloadFacts {
        pkgname,
        provides,
        depends: Vec::new(),
        deps_known: false,
        files,
        links,
        symlink_targets,
        pkg_root: None,
        resolved_payload_paths,
        all_payload_paths,
    })
}

fn write_factcache(dir: &Path, sha: &str, facts: &PayloadFacts) -> std::io::Result<()> {
    let mut out = String::new();
    out.push_str(&format!("# gsa-abi-need-check facts v4 {sha}\n"));
    out.push_str(&format!("pkg{US}{}\n", facts.pkgname));
    for prov in &facts.provides {
        out.push_str(&format!("prov{US}{prov}\n"));
    }
    let mut covered: HashSet<&str> = HashSet::new();
    for f in &facts.files {
        covered.insert(f.relpath.as_str());
        let rp = f.runpath.as_deref().unwrap_or("");
        let son = f.soname.as_deref().unwrap_or("");
        let nd = f.needed.join(&RS.to_string());
        out.push_str(&format!(
            "file{US}{}{US}{}{US}{rp}{US}{son}{US}{nd}\n",
            f.relpath,
            format_elf_class(f.class)
        ));
    }
    for l in &facts.links {
        covered.insert(l.relpath.as_str());
        let cls = l.class.map(format_elf_class).unwrap_or("");
        out.push_str(&format!("link{US}{}{US}{cls}\n", l.relpath));
    }
    for (rel, target) in &facts.symlink_targets {
        out.push_str(&format!("target{US}{rel}{US}{target}\n"));
    }
    for rel in &facts.resolved_payload_paths {
        if !covered.contains(rel.as_str()) {
            out.push_str(&format!("reg{US}{rel}\n"));
        }
    }
    for rel in &facts.all_payload_paths {
        if !facts.resolved_payload_paths.contains(rel) && !covered.contains(rel.as_str()) {
            out.push_str(&format!("sym{US}{rel}\n"));
        }
    }
    let seq = FACTCACHE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!("{sha}.facts.tmp.{}.{seq}", std::process::id()));
    let dst = dir.join(format!("{sha}.facts"));
    fs::write(&tmp, out)?;
    fs::rename(&tmp, &dst)?;
    Ok(())
}

// ── Phase 2: Resolve-or-report ──────────────────────────────────────────

struct PayloadCheckResult {
    fatal_lines: Vec<String>,
    optional_lines: Vec<String>,
    pkg_findings: usize,
    missing_stems: BTreeSet<String>,
    clean_line: Option<String>,
}

fn load_ld_cache() -> LdCacheData {
    let mut by_name: HashMap<String, Vec<(String, PathBuf)>> = HashMap::new();
    let mut stems: HashSet<String> = HashSet::new();
    let Ok(output) = Command::new("ldconfig")
        .arg("-p")
        .env("LC_ALL", "C")
        .output()
    else {
        return LdCacheData { by_name, stems };
    };
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let Some((lhs, path_raw)) = line.split_once(" => ") else {
            continue;
        };
        let lhs = lhs.trim();
        let path = path_raw.trim();
        if path.is_empty() {
            continue;
        }
        let (name, tag) = match lhs.split_once(' ') {
            Some((n, rest)) => {
                let t = rest
                    .trim()
                    .strip_prefix('(')
                    .unwrap_or(rest.trim())
                    .strip_suffix(')')
                    .unwrap_or(rest.trim())
                    .to_string();
                (n, t)
            }
            None => continue,
        };
        by_name
            .entry(name.to_string())
            .or_default()
            .push((tag, PathBuf::from(path)));
        let stem = soname_stem_trim(name);
        if stem != name {
            stems.insert(stem.to_string());
        }
    }
    LdCacheData { by_name, stems }
}

fn default_dirs_for(class: ElfClass) -> &'static [&'static str] {
    match class {
        ElfClass::X64 => &["/usr/lib", "/usr/lib64", "/lib", "/lib64"],
        ElfClass::X32 => &["/usr/lib32", "/lib32"],
    }
}

fn expand_origin(dir: &str, elf_dir: &str) -> String {
    dir.replace("${ORIGIN}", elf_dir)
        .replace("$ORIGIN", elf_dir)
}

fn host_resolves(
    soname: &str,
    runpath: Option<&str>,
    elf_dir: &str,
    class: ElfClass,
    ld_cache: &LdCache,
    memo: &Mutex<HashMap<(String, ElfClass), bool>>,
    facts: &PayloadFacts,
) -> bool {
    // Path-style DT_NEEDED: existence + matching ELF class.
    if soname.starts_with('/') {
        let p = Path::new(soname);
        return p.exists() && read_file_elf_class(p) == Some(class);
    }

    // Check runpath dirs first (not memoized across different runpaths/elf_dirs).
    if let Some(rp) = runpath {
        for raw_dir in rp.split(':') {
            if raw_dir.is_empty() {
                continue;
            }
            let dir = expand_origin(raw_dir, elf_dir);
            if dir.is_empty() {
                continue;
            }
            let candidate = format!("{}/{}", dir.trim_end_matches('/'), soname);
            if candidate.starts_with('/') {
                let norm = lexical_normalize_abs(&candidate);
                if Path::new(&norm).exists() {
                    return true;
                }
            }
            // In-memory archive $ORIGIN resolution (resolved files/symlinks only).
            if facts.pkg_root.is_none() {
                if let Some(rel) = lexical_normalize_rel(&candidate) {
                    if !rel.is_empty() && facts.resolved_payload_paths.contains(&rel) {
                        return true;
                    }
                }
            }
        }
    }

    // Memoize default dirs + ldconfig cache lookup.
    let key = (soname.to_string(), class);
    if let Ok(guard) = memo.lock() {
        if let Some(&cached) = guard.get(&key) {
            return cached;
        }
    }

    let mut resolved = false;
    for dir in default_dirs_for(class) {
        let candidate = Path::new(dir).join(soname);
        if candidate.exists() {
            resolved = true;
            break;
        }
    }
    if !resolved {
        let cache = ld_cache.get();
        if let Some(entries) = cache.by_name.get(soname) {
            for (tag, path) in entries {
                let tag_ok = match class {
                    ElfClass::X64 => tag.contains("x86-64"),
                    ElfClass::X32 => !tag.contains("x86-64"),
                };
                if tag_ok && path.exists() {
                    resolved = true;
                    break;
                }
            }
        }
    }

    if let Ok(mut guard) = memo.lock() {
        guard.insert(key, resolved);
    }
    resolved
}

fn dir_has_stem_member(dir: &Path, stem: &str) -> bool {
    let prefix = format!("{stem}.");
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    for entry in rd.flatten() {
        if let Some(name) = entry.file_name().to_str() {
            if name.starts_with(&prefix) {
                return true;
            }
        }
    }
    false
}

fn payload_has_stem_in_dir(facts: &PayloadFacts, dir_rel: &str, stem: &str) -> bool {
    let dir_prefix = if dir_rel.is_empty() {
        String::new()
    } else {
        format!("{}/", dir_rel.trim_end_matches('/'))
    };
    let stem_prefix = format!("{stem}.");
    facts.all_payload_paths.iter().any(|p| {
        if let Some(rest) = p.strip_prefix(&dir_prefix) {
            !rest.contains('/') && rest.starts_with(&stem_prefix)
        } else {
            false
        }
    })
}

fn host_stem_present(stem: &str, class: ElfClass, ld_cache: &LdCache) -> bool {
    if ld_cache.stem_present(stem) {
        return true;
    }
    for dir in default_dirs_for(class) {
        if dir_has_stem_member(Path::new(dir), stem) {
            return true;
        }
    }
    false
}

fn family_declared(facts: &PayloadFacts, stem: &str) -> bool {
    if !facts.deps_known {
        return true;
    }
    let stem_lower = stem.to_ascii_lowercase();
    let want_base = stem_lower.split(".so").next().unwrap_or(&stem_lower);
    let want = want_base.strip_prefix("lib").unwrap_or(want_base);
    let want_prefix = format!("{want}-");
    for dep in &facts.depends {
        let name = dep.strip_prefix("lib").unwrap_or(dep);
        if dep == &stem_lower || name == want || name.starts_with(&want_prefix) {
            return true;
        }
    }
    false
}

fn check_payload(
    facts: &PayloadFacts,
    config: &NeedCheckConfig,
    surface: &TxSurface,
    ld_cache: &LdCache,
    host_memo: &Mutex<HashMap<(String, ElfClass), bool>>,
    world: Option<&TransactionWorld<'_>>,
) -> PayloadCheckResult {
    if config.exclusions.covers_hook(&facts.pkgname) {
        return PayloadCheckResult {
            fatal_lines: Vec::new(),
            optional_lines: Vec::new(),
            pkg_findings: 0,
            missing_stems: BTreeSet::new(),
            clean_line: if config.quiet {
                None
            } else {
                Some(format!(
                    "abi-need-check: {}: skipped (documented ABI exclusion)",
                    facts.pkgname
                ))
            },
        };
    }

    let mut fatal_lines = Vec::new();
    let mut optional_lines = Vec::new();
    let mut pkg_findings = 0usize;
    let mut pkg_needed = 0usize;
    let mut missing_stems = BTreeSet::new();

    for file in &facts.files {
        let elf_dir = match &facts.pkg_root {
            Some(root) => match file.relpath.rsplit_once('/') {
                Some((parent, _)) => root.join(parent).to_string_lossy().into_owned(),
                None => root.to_string_lossy().into_owned(),
            },
            None => match file.relpath.rsplit_once('/') {
                Some((parent, _)) => parent.to_string(),
                None => String::new(),
            },
        };
        let file_base = basename(&file.relpath);

        for needed in &file.needed {
            if needed.is_empty() || needed.starts_with("linux-vdso.so") {
                continue;
            }
            pkg_needed += 1;

            let origin = file.relpath.rsplit_once('/').map_or("/", |(dir, _)| dir);
            let (covered, lost_provider) = if let Some(world) = world {
                let paths = world.search_paths(needed, file.class, origin, file.runpath.as_deref());
                let after = paths
                    .iter()
                    .any(|p| world.after_class(p) == Some(file.class));
                let before = !after
                    && paths
                        .iter()
                        .any(|p| world.before_class(p) == Some(file.class));
                (after, before)
            } else {
                (
                    surface.tx_sonames.contains(needed)
                        || host_resolves(
                            needed,
                            file.runpath.as_deref(),
                            &elf_dir,
                            file.class,
                            ld_cache,
                            host_memo,
                            facts,
                        ),
                    false,
                )
            };
            if !covered && config.exclusions.covers_hook(needed) {
                continue;
            }
            if !covered {
                let stem = soname_stem_trim(basename(needed));
                let mut own_family = false;
                if let Some(rp) = &file.runpath {
                    for raw_dir in rp.split(':') {
                        if raw_dir.is_empty() {
                            continue;
                        }
                        let dir = expand_origin(raw_dir, &elf_dir);
                        if dir.is_empty() {
                            continue;
                        }
                        if dir.starts_with('/') {
                            let norm = lexical_normalize_abs(&dir);
                            if dir_has_stem_member(Path::new(&norm), stem) {
                                own_family = true;
                                break;
                            }
                        }
                        if facts.pkg_root.is_none() {
                            if let Some(rel) = lexical_normalize_rel(&dir) {
                                if payload_has_stem_in_dir(facts, &rel, stem) {
                                    own_family = true;
                                    break;
                                }
                            }
                        }
                    }
                }
                if !own_family {
                    let lib_rel = match file.class {
                        ElfClass::X32 => "usr/lib32",
                        ElfClass::X64 => "usr/lib",
                    };
                    own_family = match &facts.pkg_root {
                        Some(root) => dir_has_stem_member(&root.join(lib_rel), stem),
                        None => payload_has_stem_in_dir(facts, lib_rel, stem),
                    };
                }
                if config.exempt_absent
                    && !needed.starts_with('/')
                    && !lost_provider
                    && !surface
                        .tx_provides
                        .iter()
                        .any(|name| needed == name || needed.starts_with(&format!("{name}.")))
                    && !own_family
                    && !host_stem_present(stem, file.class, ld_cache)
                    && !family_declared(facts, stem)
                {
                    optional_lines.push(format!(
                        "abi-need-check: {}: '{}' needs '{}' — no file resolves it (optional: no installed provider, and the package does not declare it)",
                        facts.pkgname, file_base, needed
                    ));
                    continue;
                }
                fatal_lines.push(format!(
                    "abi-need-check: {}: '{}' needs '{}' — no file resolves it (fatal)",
                    facts.pkgname, file_base, needed
                ));
                pkg_findings += 1;
                missing_stems.insert(stem.to_string());
            }
        }
    }

    let clean_line = if config.quiet || pkg_findings > 0 {
        None
    } else {
        Some(format!(
            "abi-need-check: {}: clean ({pkg_needed} runtime link(s))",
            facts.pkgname
        ))
    };

    PayloadCheckResult {
        fatal_lines,
        optional_lines,
        pkg_findings,
        missing_stems,
        clean_line,
    }
}

// ── Phase 3: Drop-side scan ─────────────────────────────────────────────

fn join_abi_root(root: &Path, rel: &str) -> PathBuf {
    let rel_clean = rel.strip_prefix('/').unwrap_or(rel);
    if root.as_os_str().is_empty() {
        PathBuf::from(format!("/{rel_clean}"))
    } else {
        root.join(rel_clean)
    }
}

struct LocalEntry {
    path: PathBuf,
    name: std::cell::OnceCell<Result<Option<String>, String>>,
}

impl LocalEntry {
    fn name(&self) -> Result<Option<&str>, &str> {
        match self
            .name
            .get_or_init(|| read_desc_name(&self.path.join("desc")))
        {
            Ok(name) => Ok(name.as_deref()),
            Err(error) => Err(error),
        }
    }
}

#[derive(Default)]
struct LocalCensus<'a> {
    entries: Vec<LocalEntry>,
    matching: HashMap<&'a str, Vec<usize>>,
    first_error: Option<(usize, String)>,
}

impl<'a> LocalCensus<'a> {
    fn read(localdb: &Path, names: &'a HashSet<String>) -> Self {
        let local = localdb.join("local");
        let mut census = Self::default();
        let entries = match fs::read_dir(&local) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return census,
            Err(e) => {
                census.first_error = Some((
                    0,
                    format!(
                        "local DB directory is unreadable ({}): {e}",
                        local.display()
                    ),
                ));
                return census;
            }
        };
        for entry in entries {
            let path = match entry {
                Ok(entry) => entry.path(),
                Err(e) => {
                    census.first_error.get_or_insert_with(|| {
                        (
                            census.entries.len(),
                            format!(
                                "local DB directory entry unreadable ({}): {e}",
                                local.display()
                            ),
                        )
                    });
                    continue;
                }
            };
            if !path.is_dir() {
                continue;
            }
            if let Some(filename) = path.file_name().and_then(|s| s.to_str()) {
                // A prefix twin can have an unreadable desc, which has
                // always been strict evidence for the requested prefix.
                for (separator, _) in filename.match_indices('-') {
                    if let Some(name) = names.get(&filename[..separator]) {
                        census
                            .matching
                            .entry(name)
                            .or_default()
                            .push(census.entries.len());
                    }
                }
            }
            census.entries.push(LocalEntry {
                path,
                name: std::cell::OnceCell::new(),
            });
        }
        census
    }

    fn pkg_dir(&self, name: &str) -> Result<Option<&Path>, &str> {
        let mut found = None;
        for &index in self.matching.get(name).into_iter().flatten() {
            if self
                .first_error
                .as_ref()
                .is_some_and(|(cutoff, _)| index >= *cutoff)
            {
                break;
            }
            let entry = &self.entries[index];
            if entry.name()? == Some(name) {
                found = Some(entry.path.as_path());
            }
        }
        match &self.first_error {
            Some((_, error)) => Err(error),
            None => Ok(found),
        }
    }

    fn file_owners(&self) -> HashMap<String, &str> {
        let mut owners = HashMap::new();
        for entry in &self.entries {
            let Ok(Some(owner)) = entry.name() else {
                continue;
            };
            let Ok(files) = fs::read_to_string(entry.path.join("files")) else {
                continue;
            };
            for line in files.lines() {
                if !line.is_empty() && line != "%FILES%" && !line.ends_with('/') {
                    owners.insert(line.to_string(), owner);
                }
            }
        }
        owners
    }
}

fn read_desc_name(desc_path: &Path) -> Result<Option<String>, String> {
    let text = match fs::read_to_string(desc_path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!(
                "local DB desc is unreadable ({}): {e}",
                desc_path.display()
            ))
        }
    };
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line == "%NAME%" {
            return Ok(lines.next().map(|s| s.to_string()));
        }
    }
    Ok(None)
}

fn is_elf_home_rel(rel: &str) -> bool {
    rel.starts_with("usr/lib")
        || rel.starts_with("usr/libexec")
        || rel.starts_with("usr/bin")
        || rel.starts_with("usr/sbin")
        || rel.contains(".so")
}

struct TransactionWorld<'a> {
    root: &'a Path,
    ld_cache: &'a LdCache,
    installed: HashMap<String, String>,
    incoming: HashMap<String, IncomingPath<'a>>,
    after_classes: RwLock<HashMap<String, Option<ElfClass>>>,
    host_links: RwLock<HashMap<String, Option<String>>>,
    generated_aliases: HashMap<String, ElfClass>,
}

enum IncomingPath<'a> {
    Elf(ElfClass),
    Symlink(&'a str),
    Other,
}

impl<'a> TransactionWorld<'a> {
    fn read(
        config: &'a NeedCheckConfig,
        payloads: &'a [PayloadFacts],
        ld_cache: &'a LdCache,
        local: &LocalCensus<'_>,
    ) -> (Self, Vec<String>) {
        let mut world = Self {
            root: &config.abi_root,
            ld_cache,
            installed: HashMap::new(),
            incoming: HashMap::new(),
            after_classes: RwLock::default(),
            host_links: RwLock::default(),
            generated_aliases: HashMap::new(),
        };
        let mut errors = Vec::new();
        for payload in payloads {
            for rel in &payload.all_payload_paths {
                world.incoming.insert(rel.clone(), IncomingPath::Other);
            }
        }
        for payload in payloads {
            for file in &payload.files {
                world
                    .incoming
                    .insert(file.relpath.clone(), IncomingPath::Elf(file.class));
            }
            for (rel, target) in &payload.symlink_targets {
                world
                    .incoming
                    .insert(rel.clone(), IncomingPath::Symlink(target));
            }
            let pkg = &payload.pkgname;
            let entry = match local.pkg_dir(pkg) {
                Ok(Some(entry)) => entry,
                Ok(None) => continue,
                Err(message) => {
                    errors.push(format!("abi-need-check: {pkg}: {message}"));
                    continue;
                }
            };
            match fs::read_to_string(entry.join("files")) {
                Ok(files) => {
                    for rel in files
                        .lines()
                        .filter(|rel| !rel.is_empty() && *rel != "%FILES%" && !rel.ends_with('/'))
                    {
                        world.installed.insert(rel.to_string(), pkg.clone());
                    }
                }
                Err(error) => errors.push(format!(
                    "abi-need-check: {pkg}: installed file list is unreadable ({}): {error}",
                    entry.join("files").display()
                )),
            }
        }
        // Arch runs ldconfig after library transactions. Recognize the
        // conventional versioned files it links under their SONAME in the
        // default directories, including an existing alias to a retiring file.
        for file in payloads.iter().flat_map(|payload| &payload.files) {
            let Some((dir, name)) = file.relpath.rsplit_once('/') else {
                continue;
            };
            let Some(soname) = &file.soname else {
                continue;
            };
            if !soname.starts_with("lib")
                || !soname.contains(".so.")
                || soname.contains('/')
                || !name
                    .strip_prefix(soname)
                    .is_some_and(|suffix| suffix.starts_with('.'))
                || !default_dirs_for(file.class).contains(&format!("/{dir}").as_str())
            {
                continue;
            }
            let alias = format!("{dir}/{soname}");
            if world.incoming.contains_key(&alias) {
                continue;
            }
            let host_alias = join_abi_root(world.root, &alias);
            let can_link = world.installed.contains_key(&alias)
                || match fs::symlink_metadata(host_alias) {
                    Ok(stat) => stat.is_symlink(),
                    Err(error) => error.kind() == io::ErrorKind::NotFound,
                };
            if can_link {
                world.generated_aliases.insert(alias, file.class);
            }
        }
        (world, errors)
    }

    fn search_paths(
        &self,
        needed: &str,
        class: ElfClass,
        origin: &str,
        runpath: Option<&str>,
    ) -> Vec<String> {
        if needed.contains('/') {
            let path = expand_origin(needed, &format!("/{}", origin.trim_start_matches('/')));
            return if path.starts_with('/') {
                lexical_normalize_rel(path.trim_start_matches('/'))
                    .into_iter()
                    .collect()
            } else {
                Vec::new()
            };
        }

        let origin = format!("/{}", origin.trim_matches('/'));
        let mut paths: Vec<_> = runpath
            .unwrap_or("")
            .split(':')
            .filter(|dir| !dir.is_empty())
            .map(|dir| expand_origin(dir, &origin))
            .filter(|dir| dir.starts_with('/'))
            .map(|dir| format!("{}/{needed}", dir.trim_end_matches('/')))
            .collect();
        paths.extend(
            default_dirs_for(class)
                .iter()
                .map(|dir| format!("{dir}/{needed}")),
        );
        if let Some(entries) = self.ld_cache.get().by_name.get(needed) {
            paths.extend(
                entries
                    .iter()
                    .filter(|(tag, _)| (class == ElfClass::X64) == tag.contains("x86-64"))
                    .map(|(_, path)| path.to_string_lossy().into_owned()),
            );
        }
        paths
            .iter()
            .filter_map(|path| lexical_normalize_rel(path.trim_start_matches('/')))
            .collect()
    }

    fn before_class(&self, path: &str) -> Option<ElfClass> {
        self.follow(path, false).0
    }

    fn after_class(&self, path: &str) -> Option<ElfClass> {
        if let Ok(cache) = self.after_classes.read() {
            if let Some(&class) = cache.get(path) {
                return class;
            }
        }
        let class = self.follow(path, true).0;
        if let Ok(mut cache) = self.after_classes.write() {
            cache.insert(path.to_string(), class);
        }
        class
    }

    fn host_link(&self, path: &str) -> Option<String> {
        if let Ok(cache) = self.host_links.read() {
            if let Some(target) = cache.get(path) {
                return target.clone();
            }
        }
        let target = fs::read_link(join_abi_root(self.root, path))
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
        if let Ok(mut cache) = self.host_links.write() {
            cache.insert(path.to_string(), target.clone());
        }
        target
    }

    fn follow(&self, path: &str, after: bool) -> (Option<ElfClass>, Option<&str>) {
        let mut rel = path.to_owned();
        let mut owner = None;
        'resolve: for _ in 0..40 {
            for end in rel
                .match_indices('/')
                .map(|(index, _)| index)
                .chain([rel.len()])
            {
                let prefix = &rel[..end];
                let is_leaf = end == rel.len();
                let target = if after {
                    match self.incoming.get(prefix) {
                        Some(IncomingPath::Elf(class)) if is_leaf => return (Some(*class), owner),
                        Some(IncomingPath::Elf(_) | IncomingPath::Other) => return (None, owner),
                        Some(IncomingPath::Symlink(target)) => Some((*target).to_string()),
                        None if is_leaf && self.generated_aliases.contains_key(prefix) => {
                            return (self.generated_aliases.get(prefix).copied(), owner);
                        }
                        None if self.installed.contains_key(prefix) => return (None, owner),
                        None => self.host_link(prefix),
                    }
                } else {
                    if let Some(pkg) = self.installed.get(prefix) {
                        owner = Some(pkg.as_str());
                    }
                    self.host_link(prefix)
                };

                if let Some(target) = target {
                    let target = if let Some(absolute) = target.strip_prefix('/') {
                        lexical_normalize_rel(absolute)
                    } else {
                        resolve_archive_symlink(prefix, &target)
                    };
                    let Some(target) = target else {
                        return (None, owner);
                    };
                    rel = format!("{target}{}", &rel[end..]);
                    continue 'resolve;
                }
            }
            return (read_file_elf_class(&join_abi_root(self.root, &rel)), owner);
        }
        (None, owner)
    }
}

fn collect_drop_candidates(abi_root: &Path, out: &mut Vec<PathBuf>) {
    for rel in DROP_SCAN_ROOTS {
        let root = join_abi_root(abi_root, rel);
        if root.is_dir() {
            walk_drop_candidates(&root, out);
        }
    }
}

fn walk_drop_candidates(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            walk_drop_candidates(&path, out);
        } else if ft.is_file() {
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            let is_so = name.contains(".so");
            let is_exec = entry
                .metadata()
                .map(|m| m.permissions().mode() & 0o100 != 0)
                .unwrap_or(false);
            if is_so || is_exec {
                out.push(path);
            }
        }
    }
}

fn run_drop_scan(
    config: &NeedCheckConfig,
    surface: &TxSurface,
    world: &TransactionWorld<'_>,
    local: &LocalCensus<'_>,
) -> Vec<String> {
    let mut lines = Vec::new();

    // Skip the consumer census unless a previously loadable path or alias changes.
    let paths: Vec<_> = world.installed.keys().collect();
    let changed = parallel_map(&paths, |path| {
        if let Some(target) = world.host_link(path) {
            return !matches!(world.incoming.get(*path),
                Some(IncomingPath::Symlink(next)) if **next == target);
        }
        is_elf_home_rel(path)
            && world
                .before_class(path)
                .is_some_and(|class| world.after_class(path) != Some(class))
    });
    if !changed.into_iter().any(|changed| changed) {
        return lines;
    }

    let mut candidates = Vec::new();
    collect_drop_candidates(&config.abi_root, &mut candidates);
    let hits_per_file = parallel_map(&candidates, |path| {
        if !file_starts_with_elf_magic(path) {
            return Vec::new();
        }
        let Ok(bytes) = fs::read(path) else {
            return Vec::new();
        };
        let Some(info) = dynamic_info(&bytes) else {
            return Vec::new();
        };
        let Ok(rel) = path.strip_prefix(join_abi_root(&config.abi_root, "")) else {
            return Vec::new();
        };
        let origin = rel.parent().and_then(Path::to_str).unwrap_or("");
        let mut out = Vec::new();
        for needed in info.needed {
            if config.exclusions.covers_hook(&needed) {
                continue;
            }
            let paths = world.search_paths(&needed, info.class, origin, info.runpath.as_deref());
            if paths
                .iter()
                .any(|p| world.after_class(p) == Some(info.class))
            {
                continue;
            }
            let provider = paths.iter().find_map(|path| {
                let (class, owner) = world.follow(path, false);
                owner.filter(|_| class == Some(info.class))
            });
            if let Some(provider) = provider {
                out.push(((needed, provider.to_string()), path.clone()));
            }
        }
        out
    });

    let mut file_owners = None;
    let mut owner_by_path = HashMap::new();
    let mut needing: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();

    for (key, path) in hits_per_file.into_iter().flatten() {
        let owner_opt = owner_by_path.entry(path.clone()).or_insert_with(|| {
            Command::new("pacman")
                .arg("-Qoq")
                .arg(&path)
                .env("LC_ALL", "C")
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| {
                    let owner = String::from_utf8_lossy(&o.stdout);
                    let owner = owner.trim();
                    (!owner.is_empty()).then(|| owner.to_string())
                })
                .or_else(|| {
                    let map = file_owners.get_or_insert_with(|| local.file_owners());
                    let rel = path
                        .strip_prefix(join_abi_root(&config.abi_root, ""))
                        .ok()?;
                    map.get(rel.to_string_lossy().as_ref())
                        .map(|owner| (*owner).to_string())
                })
        });

        let owner = match owner_opt {
            None => path.to_string_lossy().into_owned(),
            Some(o) => {
                if surface.pkgnames.contains(o.as_str()) {
                    continue;
                }
                if config.exclusions.covers_hook(o) {
                    continue;
                }
                o.clone()
            }
        };
        needing.entry(key).or_default().insert(owner);
    }

    for ((needed, provider), owners) in needing {
        let owner_list: Vec<&str> = owners.iter().map(String::as_str).collect();
        lines.push(format!(
            "warning: abi-need-check: {provider}: drops {needed} (installed consumers: {})",
            owner_list.join(", ")
        ));
        for owner in owner_list {
            lines.push(format!("abi-need-check: need-rebuild {owner} {needed}"));
        }
    }
    lines
}

// ── Abort-path attribution ──────────────────────────────────────────────

fn report_owned_providers(binpkg_index: &Path, missing_stems: &BTreeSet<String>) -> Option<String> {
    if missing_stems.is_empty() {
        return None;
    }
    let file = File::open(binpkg_index).ok()?;
    let reader = BufReader::new(file);
    let patterns: Vec<String> = missing_stems.iter().map(|s| format!("\"{s}=")).collect();
    let mut owned = BTreeSet::new();

    for line in reader.lines().map_while(Result::ok) {
        if !patterns.iter().any(|p| line.contains(p)) {
            continue;
        }
        if let Some(id) = extract_recipe_id(&line) {
            owned.insert(id);
        }
    }
    if owned.is_empty() {
        return None;
    }
    let limited: Vec<String> = owned.into_iter().take(8).collect();
    Some(limited.join(" "))
}

fn extract_recipe_id(line: &str) -> Option<String> {
    let needle = "\"recipe_id\":\"";
    let start = line.find(needle)? + needle.len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "gsa-need-check-test-{}-{}-{tag}",
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn elf64_bytes(soname: Option<&str>, needed: &[&str], runpath: Option<&str>) -> Vec<u8> {
        let mut dynstr = vec![0u8];
        let mut entries: Vec<(u64, u64)> = Vec::new();
        if let Some(s) = soname {
            let off = dynstr.len() as u64;
            dynstr.extend_from_slice(s.as_bytes());
            dynstr.push(0);
            entries.push((14, off)); // DT_SONAME
        }
        for n in needed {
            let off = dynstr.len() as u64;
            dynstr.extend_from_slice(n.as_bytes());
            dynstr.push(0);
            entries.push((1, off)); // DT_NEEDED
        }
        if let Some(rp) = runpath {
            let off = dynstr.len() as u64;
            dynstr.extend_from_slice(rp.as_bytes());
            dynstr.push(0);
            entries.push((29, off)); // DT_RUNPATH
        }
        let dyn_count = (entries.len() + 3) as u64; // + DT_STRTAB + DT_STRSZ + DT_NULL
        let dyn_off = 64u64 + 56 + 56;
        let dyn_size = dyn_count * 16;
        let strtab_off = dyn_off + dyn_size;
        entries.push((5, strtab_off)); // DT_STRTAB
        entries.push((10, dynstr.len() as u64)); // DT_STRSZ
        let total = strtab_off + dynstr.len() as u64;

        let mut out = Vec::new();
        // ELF64 header
        out.extend_from_slice(&[0x7f, b'E', b'L', b'F', 2, 1, 1, 0]);
        out.extend_from_slice(&[0u8; 8]);
        out.extend_from_slice(&3u16.to_le_bytes()); // ET_DYN
        out.extend_from_slice(&62u16.to_le_bytes()); // EM_X86_64
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&64u64.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&64u16.to_le_bytes());
        out.extend_from_slice(&56u16.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&64u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        // PT_LOAD
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&5u32.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&total.to_le_bytes());
        out.extend_from_slice(&total.to_le_bytes());
        out.extend_from_slice(&0x1000u64.to_le_bytes());
        // PT_DYNAMIC
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&6u32.to_le_bytes());
        out.extend_from_slice(&dyn_off.to_le_bytes());
        out.extend_from_slice(&dyn_off.to_le_bytes());
        out.extend_from_slice(&dyn_off.to_le_bytes());
        out.extend_from_slice(&dyn_size.to_le_bytes());
        out.extend_from_slice(&dyn_size.to_le_bytes());
        out.extend_from_slice(&8u64.to_le_bytes());
        for (tag, val) in entries {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&val.to_le_bytes());
        }
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&dynstr);
        out
    }

    fn write_zst_archive(path: &Path, pkginfo: &str, files: &[(&str, &[u8])]) {
        let f = File::create(path).unwrap();
        let encoder = zstd::stream::write::Encoder::new(f, 0).unwrap();
        let mut builder = tar::Builder::new(encoder);

        let mut hdr = tar::Header::new_gnu();
        hdr.set_size(pkginfo.len() as u64);
        hdr.set_mode(0o644);
        hdr.set_cksum();
        builder
            .append_data(&mut hdr, ".PKGINFO", pkginfo.as_bytes())
            .unwrap();

        for (rel, data) in files {
            let mut hdr = tar::Header::new_gnu();
            hdr.set_size(data.len() as u64);
            hdr.set_mode(0o755);
            hdr.set_cksum();
            builder.append_data(&mut hdr, rel, *data).unwrap();
        }
        let encoder = builder.into_inner().unwrap();
        let mut f = encoder.finish().unwrap();
        f.flush().unwrap();
    }

    #[test]
    fn kernel_class_exact_matching() {
        assert!(kernel_class("linux"));
        assert!(kernel_class("linux-cachyos"));
        assert!(kernel_class("linux-firmware"));
        assert!(!kernel_class("linux-cachyos-headers"));
        assert!(!kernel_class("linux-tools"));
        assert!(!kernel_class("linux-firmware-dkms"));
    }

    #[test]
    fn soname_stem_trim_and_exclusions() {
        assert_eq!(soname_stem_trim("libfoo.so.1.2"), "libfoo.so");
        assert_eq!(soname_stem_trim("libfoo.so"), "libfoo.so");
        assert_eq!(soname_stem_trim("pkg-name"), "pkg-name");
        let excl = AbiExclusions::parse(
            Path::new("exclusions.conf"),
            "libcuda.so|driver library|2027-01-01\nspecial-pkg|documented gap|2027-01-01",
        )
        .unwrap();
        assert!(excl.covers_hook("libcuda.so.1"));
        assert!(excl.covers_hook("/usr/lib/libcuda.so.1"));
        assert!(excl.covers_hook("special-pkg"));
        assert!(!excl.covers_hook("libfoo.so.1"));
    }

    #[test]
    fn clean_archive_and_fatal_missing_soname_with_attribution() {
        let dir = temp_dir("basic");
        let clean_pkg = dir.join("good-1.0-1-x86_64.pkg.tar.zst");
        let lib = elf64_bytes(Some("libgood.so.1"), &["linux-vdso.so.1"], None);
        let bin = elf64_bytes(None, &["libgood.so.1"], None);
        write_zst_archive(
            &clean_pkg,
            "pkgname = good\nprovides = libgood.so=1-64\n",
            &[("usr/lib/libgood.so.1", &lib), ("usr/bin/good", &bin)],
        );

        let cfg = NeedCheckConfig {
            factcache_dir: Some(dir.join("factcache")),
            binpkg_index: dir.join("missing.jsonl"),
            ..NeedCheckConfig::default()
        };
        let rep = run_need_check(&cfg, &[clean_pkg.to_string_lossy().into_owned()]);
        assert_eq!(rep.exit_code, 0);
        assert_eq!(rep.findings, 0);
        assert!(rep.lines.iter().any(|l| l.contains("good: clean")));

        // Fatal missing soname + binpkg attribution.
        let bad_pkg = dir.join("bad-1.0-1-x86_64.pkg.tar.zst");
        let bad_bin = elf64_bytes(None, &["libghost.so.9"], None);
        write_zst_archive(&bad_pkg, "pkgname = bad\n", &[("usr/bin/bad", &bad_bin)]);
        let idx = dir.join("binpkg.jsonl");
        fs::write(
            &idx,
            "{\"recipe_id\":\"ghost-git\",\"provides\":[\"libghost.so=10-64\"]}\n",
        )
        .unwrap();
        let cfg2 = NeedCheckConfig {
            factcache_dir: Some(dir.join("factcache")),
            binpkg_index: idx,
            ..NeedCheckConfig::default()
        };
        let rep2 = run_need_check(&cfg2, &[bad_pkg.to_string_lossy().into_owned()]);
        assert_eq!(rep2.exit_code, 1);
        assert_eq!(rep2.findings, 1);
        assert!(rep2
            .lines
            .iter()
            .any(|l| l.contains("bad: 'bad' needs 'libghost.so.9' — no file resolves it (fatal)")));
        assert!(rep2
            .lines
            .iter()
            .any(|l| l.contains("gsa-owned provider behind: ghost-git")));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn exempt_absent_reports_optional_on_stderr() {
        let dir = temp_dir("optional");
        let pkg = dir.join("optapp-1.0-1-x86_64.pkg.tar.zst");
        let bin = elf64_bytes(None, &["libnonexistentopt.so.7"], None);
        write_zst_archive(&pkg, "pkgname = optapp\n", &[("usr/bin/optapp", &bin)]);
        let cfg = NeedCheckConfig {
            exempt_absent: true,
            factcache_dir: None,
            binpkg_index: dir.join("none.jsonl"),
            ..NeedCheckConfig::default()
        };
        let rep = run_need_check(&cfg, &[pkg.to_string_lossy().into_owned()]);
        assert_eq!(rep.exit_code, 0);
        assert_eq!(rep.findings, 0);
        assert!(rep
            .stderr_lines
            .iter()
            .any(|l| l.contains("optional: no installed provider")));

        let _ = fs::remove_dir_all(&dir);
    }
}
