//! Integration tests for the install decision seam (contract §E): plan-row
//! generation for every decision class against real tiny `.pkg.tar.zst`
//! archives, a synthetic installed DB, and crafted ELF members. Scratch
//! trees live under `std::env::temp_dir()` and are removed at the end of
//! each test.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gsa_install::{
    consume_repair_marker, decide, decide_mode, decide_with_repairs, discover_recipe,
    install_built_package, repair_marker_key, rollback_registration_names, rows_rc,
    stage_repair_markers, Candidate, DecideMode, DecisionContext, EmptyListPolicy, InstallRun,
    InstalledPackage, LocalDb,
};
use gsa_model::{Decision, Group, RecipeId, TopologyRecord};

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "gsa-install-test-{name}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_archive(path: &Path, entries: &[(&str, &[u8])]) {
    let file = File::create(path).unwrap();
    let enc = zstd::Encoder::new(file, 0).unwrap();
    let mut builder = tar::Builder::new(enc);
    for (name, data) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, name, *data).unwrap();
    }
    let enc = builder.into_inner().unwrap();
    enc.finish().unwrap();
}

/// A minimal `.PKGINFO` body. `version` is makepkg's `pkgver` field (the
/// full `pkgver-pkgrel`); canonical form becomes `0:<version>`.
fn pkginfo_body(pkgname: &str, version: &str, provides: &[&str]) -> Vec<u8> {
    let mut body =
        format!("pkgbase = {pkgname}\npkgname = {pkgname}\npkgver = {version}\narch = x86_64\n");
    for provide in provides {
        body.push_str(&format!("provides = {provide}\n"));
    }
    body.into_bytes()
}

fn candidate(path: &Path, recipe_dir: Option<&Path>) -> Candidate {
    Candidate {
        archive: path.to_path_buf(),
        recipe_dir: recipe_dir.map(|d| d.to_path_buf()),
        recipe_trusted: recipe_dir.is_some(),
    }
}

fn checked_ctx() -> DecisionContext {
    DecisionContext {
        mode: DecideMode::Checked,
        empty_list: EmptyListPolicy::Refuse,
        ..Default::default()
    }
}

fn force_ctx() -> DecisionContext {
    DecisionContext {
        mode: DecideMode::Force,
        empty_list: EmptyListPolicy::Noop,
        ..Default::default()
    }
}

fn rendered(rows: &[gsa_model::DecisionRow]) -> Vec<String> {
    rows.iter().map(|r| r.render()).collect()
}

/// A minimal section-less ELF64 image carrying one `DT_NEEDED` entry.
/// Layout: ehdr (64) | PT_LOAD phdr (56) | PT_DYNAMIC phdr (56) |
/// 4 dynamic entries (64) | dynstr.
fn elf64_with_needed(soname: &str) -> Vec<u8> {
    let mut dynstr = vec![0u8];
    dynstr.extend_from_slice(soname.as_bytes());
    dynstr.push(0);
    let dynstr_off: u64 = 64 + 56 + 56 + 64;
    let total = dynstr_off + dynstr.len() as u64;

    let mut out = Vec::new();
    out.extend_from_slice(&[0x7f, b'E', b'L', b'F', 2, 1, 1, 0]);
    out.extend_from_slice(&[0u8; 8]);
    out.extend_from_slice(&3u16.to_le_bytes()); // ET_DYN
    out.extend_from_slice(&62u16.to_le_bytes()); // EM_X86_64
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&0u64.to_le_bytes()); // e_entry
    out.extend_from_slice(&64u64.to_le_bytes()); // e_phoff
    out.extend_from_slice(&0u64.to_le_bytes()); // e_shoff
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&64u16.to_le_bytes());
    out.extend_from_slice(&56u16.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes()); // e_phnum
    out.extend_from_slice(&64u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    // PT_LOAD covering the whole file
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
    out.extend_from_slice(&176u64.to_le_bytes());
    out.extend_from_slice(&176u64.to_le_bytes());
    out.extend_from_slice(&176u64.to_le_bytes());
    out.extend_from_slice(&64u64.to_le_bytes());
    out.extend_from_slice(&64u64.to_le_bytes());
    out.extend_from_slice(&8u64.to_le_bytes());
    for (tag, val) in [
        (1u64, 1u64), // DT_NEEDED
        (5u64, dynstr_off),
        (10u64, dynstr.len() as u64),
        (0u64, 0u64), // DT_NULL
    ] {
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&val.to_le_bytes());
    }
    out.extend_from_slice(&dynstr);
    out
}

fn set_mtime(path: &Path, time: SystemTime) {
    File::open(path).unwrap().set_modified(time).unwrap();
}

fn installed(
    name: &str,
    version: &str,
    provides: &[&str],
    depends: &[&str],
    install_date: Option<SystemTime>,
) -> InstalledPackage {
    InstalledPackage {
        name: name.to_string(),
        version: version.to_string(),
        base: Some(name.to_string()),
        desc: None,
        provides: provides.iter().map(|s| s.to_string()).collect(),
        depends: depends.iter().map(|s| s.to_string()).collect(),
        files: Vec::new(),
        install_date,
    }
}

// ─── decision classes ────────────────────────────────────────────────────────

#[test]
fn force_mode_installs_every_surviving_candidate() {
    let dir = scratch("force-install");
    let archive = dir.join("foo-1.0-1-x86_64.pkg.tar.zst");
    write_archive(
        &archive,
        &[(".PKGINFO", &pkginfo_body("foo", "1.0-1", &[]))],
    );
    let rows = decide(
        std::slice::from_ref(&candidate(&archive, None)),
        &force_ctx(),
        &LocalDb::default(),
    )
    .unwrap();
    assert_eq!(rendered(&rows), vec!["foo install ok".to_string()]);
    assert_eq!(rows_rc(&rows), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same package named twice (one path two spellings, or a copy) is ONE
/// transaction entry: pacman refuses a transaction carrying the same
/// name+version twice ("duplicate target"), which used to make the plan say
/// `install ok` and the run fail rc 4 (blind-review finding, 2026-11-11).
#[test]
fn duplicate_candidates_collapse_to_one_transaction_entry() {
    let dir = scratch("duplicate");
    let archive = dir.join("foo-1.0-1-x86_64.pkg.tar.zst");
    write_archive(
        &archive,
        &[(".PKGINFO", &pkginfo_body("foo", "1.0-1", &[]))],
    );
    let copy = dir.join("copy-of-foo.pkg.tar.zst");
    std::fs::copy(&archive, &copy).unwrap();

    let rows = decide(
        &[
            candidate(&archive, None),
            candidate(&archive, None),
            candidate(&copy, None),
        ],
        &force_ctx(),
        &LocalDb::default(),
    )
    .unwrap();
    assert_eq!(rendered(&rows), vec!["foo install ok".to_string()]);
    assert_eq!(rows_rc(&rows), 0);

    // A different version is a different package: never collapsed.
    let newer = dir.join("foo-2.0-1-x86_64.pkg.tar.zst");
    write_archive(&newer, &[(".PKGINFO", &pkginfo_body("foo", "2.0-1", &[]))]);
    let rows = decide(
        &[candidate(&archive, None), candidate(&newer, None)],
        &force_ctx(),
        &LocalDb::default(),
    )
    .unwrap();
    assert_eq!(
        rows.len(),
        2,
        "a different version is a different package and is never collapsed: {:?}",
        rendered(&rows)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn checked_mode_skips_already_current_and_installs_on_doubt() {
    let dir = scratch("skip");
    let archive = dir.join("foo-1.0-1-x86_64.pkg.tar.zst");
    write_archive(
        &archive,
        &[(".PKGINFO", &pkginfo_body("foo", "1.0-1", &[]))],
    );
    let old = SystemTime::now() - Duration::from_secs(3600);
    set_mtime(&archive, old);

    // Exact version + install date not older than the archive → skip.
    let db = LocalDb::from_packages(vec![installed(
        "foo",
        "0:1.0-1",
        &[],
        &[],
        Some(SystemTime::now()),
    )]);
    let rows = decide(
        std::slice::from_ref(&candidate(&archive, None)),
        &checked_ctx(),
        &db,
    )
    .unwrap();
    assert_eq!(
        rendered(&rows),
        vec!["foo skip already-current 0:1.0-1".to_string()]
    );
    assert_eq!(rows_rc(&rows), 0);

    // Doubt installs: a missing install date keeps the archive in the set.
    let db_doubt = LocalDb::from_packages(vec![installed("foo", "0:1.0-1", &[], &[], None)]);
    let rows = decide(
        std::slice::from_ref(&candidate(&archive, None)),
        &checked_ctx(),
        &db_doubt,
    )
    .unwrap();
    assert_eq!(rendered(&rows), vec!["foo install ok".to_string()]);

    // Doubt installs: a version mismatch installs.
    let db_other = LocalDb::from_packages(vec![installed(
        "foo",
        "0:0.9-1",
        &[],
        &[],
        Some(SystemTime::now()),
    )]);
    let rows = decide(
        std::slice::from_ref(&candidate(&archive, None)),
        &checked_ctx(),
        &db_other,
    )
    .unwrap();
    assert_eq!(rendered(&rows), vec!["foo install ok".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn checked_mode_installs_when_the_archive_is_newer_than_the_install() {
    let dir = scratch("newer");
    let archive = dir.join("foo-1.0-1-x86_64.pkg.tar.zst");
    write_archive(
        &archive,
        &[(".PKGINFO", &pkginfo_body("foo", "1.0-1", &[]))],
    );
    // The archive was rebuilt AFTER the install: a same-version rebuild
    // still installs (rule 11's freshness guard, nanosecond compare).
    set_mtime(&archive, SystemTime::now());
    let db = LocalDb::from_packages(vec![installed(
        "foo",
        "0:1.0-1",
        &[],
        &[],
        Some(SystemTime::now() - Duration::from_secs(3600)),
    )]);
    let rows = decide(
        std::slice::from_ref(&candidate(&archive, None)),
        &checked_ctx(),
        &db,
    )
    .unwrap();
    assert_eq!(rendered(&rows), vec!["foo install ok".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn force_mode_bypasses_the_same_version_skip() {
    let dir = scratch("force-skip");
    let archive = dir.join("foo-1.0-1-x86_64.pkg.tar.zst");
    write_archive(
        &archive,
        &[(".PKGINFO", &pkginfo_body("foo", "1.0-1", &[]))],
    );
    set_mtime(&archive, SystemTime::now() - Duration::from_secs(3600));
    let db = LocalDb::from_packages(vec![installed(
        "foo",
        "0:1.0-1",
        &[],
        &[],
        Some(SystemTime::now()),
    )]);
    let rows = decide(
        std::slice::from_ref(&candidate(&archive, None)),
        &force_ctx(),
        &db,
    )
    .unwrap();
    assert_eq!(rendered(&rows), vec!["foo install ok".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pgo_payload_gate_refuses_an_instrumented_recipe() {
    let dir = scratch("pgo");
    let recipe = dir.join("recipe");
    std::fs::create_dir_all(&recipe).unwrap();
    std::fs::write(
        recipe.join("PKGBUILD"),
        "build() {\n  CFLAGS=\"$CFLAGS -fprofile-generate=/build/prof\"\n}\n",
    )
    .unwrap();
    let archive = recipe.join("foo-1.0-1-x86_64.pkg.tar.zst");
    let mut payload = b"\x7fELF noise ".to_vec();
    payload.extend_from_slice(b"/x/y.gcda");
    payload.extend_from_slice(b" tail");
    write_archive(
        &archive,
        &[
            (".PKGINFO", &pkginfo_body("foo", "1.0-1", &[])),
            ("usr/bin/foo", &payload),
        ],
    );
    let rows = decide(
        std::slice::from_ref(&candidate(&archive, Some(&recipe))),
        &force_ctx(),
        &LocalDb::default(),
    )
    .unwrap();
    let want = [
        format!("foo refuse pgo-hit {} usr/bin/foo", archive.display()),
        format!("foo refuse pgo-instrumented {}", archive.display()),
    ];
    assert_eq!(rendered(&rows), want);
    assert_eq!(rows_rc(&rows), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pgo_payload_gate_ignores_glob_literals() {
    let dir = scratch("pgo-glob");
    let recipe = dir.join("recipe");
    std::fs::create_dir_all(&recipe).unwrap();
    std::fs::write(
        recipe.join("PKGBUILD"),
        "build() {\n  CFLAGS=\"$CFLAGS -fprofile-generate=/build/prof\"\n}\n",
    )
    .unwrap();
    let archive = recipe.join("foo-1.0-1-x86_64.pkg.tar.zst");
    write_archive(
        &archive,
        &[
            (".PKGINFO", &pkginfo_body("foo", "1.0-1", &[])),
            ("usr/bin/ctest", b"coverage output goes to /*.gcda glob"),
        ],
    );
    let rows = decide(
        std::slice::from_ref(&candidate(&archive, Some(&recipe))),
        &force_ctx(),
        &LocalDb::default(),
    )
    .unwrap();
    assert_eq!(rendered(&rows), vec!["foo install ok".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn needed_probe_refuses_an_unresolvable_soname() {
    let dir = scratch("needed");
    let archive = dir.join("foo-1.0-1-x86_64.pkg.tar.zst");
    write_archive(
        &archive,
        &[
            (".PKGINFO", &pkginfo_body("foo", "1.0-1", &[])),
            ("usr/bin/foo", &elf64_with_needed("libmissing.so.1")),
        ],
    );
    let rows = decide(
        std::slice::from_ref(&candidate(&archive, None)),
        &force_ctx(),
        &LocalDb::default(),
    )
    .unwrap();
    assert_eq!(
        rendered(&rows),
        vec![format!(
            "foo refuse needed {} usr/bin/foo libmissing.so.1",
            archive.display()
        )]
    );
    assert_eq!(rows_rc(&rows), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn needed_probe_accepts_sonames_the_transaction_ships() {
    let dir = scratch("needed-shipped");
    let archive = dir.join("foo-1.0-1-x86_64.pkg.tar.zst");
    write_archive(
        &archive,
        &[
            (".PKGINFO", &pkginfo_body("foo", "1.0-1", &[])),
            ("usr/bin/foo", &elf64_with_needed("libmissing.so.1")),
            ("usr/lib/libmissing.so.1", b"the shipped provider"),
        ],
    );
    let rows = decide(
        std::slice::from_ref(&candidate(&archive, None)),
        &force_ctx(),
        &LocalDb::default(),
    )
    .unwrap();
    assert_eq!(rendered(&rows), vec!["foo install ok".to_string()]);

    // The base-system sonames skip the probe entirely.
    let archive2 = dir.join("bar-1.0-1-x86_64.pkg.tar.zst");
    write_archive(
        &archive2,
        &[
            (".PKGINFO", &pkginfo_body("bar", "1.0-1", &[])),
            ("usr/bin/bar", &elf64_with_needed("libc.so.6")),
        ],
    );
    let rows = decide(
        std::slice::from_ref(&candidate(&archive2, None)),
        &force_ctx(),
        &LocalDb::default(),
    )
    .unwrap();
    assert_eq!(rendered(&rows), vec!["bar install ok".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn needed_probe_refuses_cross_class_and_dangling_owned_files() {
    let dir = scratch("needed-truth");
    let probe = dir.join("root");
    std::fs::create_dir_all(probe.join("usr/lib32")).unwrap();
    std::fs::write(probe.join("usr/lib32/libgone.so.1"), b"\x7fELF").unwrap();

    // A 64-bit member's need must not resolve through a lib32-owned file.
    let archive = dir.join("app-1.0-1-x86_64.pkg.tar.zst");
    write_archive(
        &archive,
        &[
            (".PKGINFO", &pkginfo_body("app", "1.0-1", &[])),
            ("usr/lib/libapp.so.1", &elf64_with_needed("libgone.so.1")),
        ],
    );
    let db = LocalDb::from_packages_at(
        probe.clone(),
        vec![InstalledPackage {
            name: "lib32-gone".to_string(),
            version: "0:1-1".to_string(),
            base: Some("lib32-gone".to_string()),
            desc: None,
            provides: vec![],
            depends: vec![],
            files: vec!["usr/lib32/libgone.so.1".to_string()],
            install_date: None,
        }],
    );
    let rows = decide(
        std::slice::from_ref(&candidate(&archive, None)),
        &force_ctx(),
        &db,
    )
    .unwrap();
    assert_eq!(
        rendered(&rows),
        vec![format!(
            "app refuse needed {} usr/lib/libapp.so.1 libgone.so.1",
            archive.display()
        )]
    );

    // A listed-but-dangling owned path (the `tk` `libtk.so` class)
    // resolves nothing.
    let archive2 = dir.join("tool-1.0-1-x86_64.pkg.tar.zst");
    write_archive(
        &archive2,
        &[
            (".PKGINFO", &pkginfo_body("tool", "1.0-1", &[])),
            ("usr/bin/tool", &elf64_with_needed("libtk.so")),
        ],
    );
    let db2 = LocalDb::from_packages_at(
        probe.clone(),
        vec![InstalledPackage {
            name: "tk".to_string(),
            version: "0:9-1".to_string(),
            base: Some("tk".to_string()),
            desc: None,
            provides: vec![],
            depends: vec![],
            files: vec!["usr/lib/libtk.so".to_string()],
            install_date: None,
        }],
    );
    let rows = decide(
        std::slice::from_ref(&candidate(&archive2, None)),
        &force_ctx(),
        &db2,
    )
    .unwrap();
    assert_eq!(
        rendered(&rows),
        vec![format!(
            "tool refuse needed {} usr/bin/tool libtk.so",
            archive2.display()
        )]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn needed_probe_refuses_shipped_bytes_from_the_other_class() {
    let dir = scratch("needed-shipped32");
    let archive = dir.join("app-1.0-1-x86_64.pkg.tar.zst");
    write_archive(
        &archive,
        &[
            (".PKGINFO", &pkginfo_body("app", "1.0-1", &[])),
            ("usr/lib/libapp.so.1", &elf64_with_needed("libgone.so.1")),
            ("usr/lib32/libgone.so.1", b"\x7fELF lib32 provider"),
        ],
    );
    let rows = decide(
        std::slice::from_ref(&candidate(&archive, None)),
        &force_ctx(),
        &LocalDb::default(),
    )
    .unwrap();
    assert_eq!(
        rendered(&rows),
        vec![format!(
            "app refuse needed {} usr/lib/libapp.so.1 libgone.so.1",
            archive.display()
        )],
        "lib32-shipped bytes must never resolve a 64-bit member's need"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn abi_soname_gate_is_conditional_on_exposure() {
    let dir = scratch("abi");
    // Zero exposure: the provide disappears and nothing links or pins it —
    // rule 25(d) plans the move clean (the abi-soname row is a refusal row
    // and never rides a clean plan).
    let archive = dir.join("foo-2.0-1-x86_64.pkg.tar.zst");
    write_archive(
        &archive,
        &[(".PKGINFO", &pkginfo_body("foo", "2.0-1", &[]))],
    );
    let db = LocalDb::from_packages(vec![installed(
        "foo",
        "0:1.0-1",
        &["libfoo.so=1-64"],
        &[],
        Some(SystemTime::now()),
    )]);
    let rows = decide(
        std::slice::from_ref(&candidate(&archive, None)),
        &force_ctx(),
        &db,
    )
    .unwrap();
    assert_eq!(rendered(&rows), vec!["foo install ok".to_string()]);
    assert_eq!(rows_rc(&rows), 0);

    // An out-of-tree declared pinner strands the move: the abi-soname row
    // rides the refusal plan alongside the pinner's exact depstring — and a
    // version move names both sides (installed → built).
    let archive2 = dir.join("foo-2.1-1-x86_64.pkg.tar.zst");
    write_archive(
        &archive2,
        &[(
            ".PKGINFO",
            &pkginfo_body("foo", "2.1-1", &["libfoo.so=2-64"]),
        )],
    );
    let db = LocalDb::from_packages(vec![
        installed(
            "foo",
            "0:1.0-1",
            &["libfoo.so=1-64"],
            &[],
            Some(SystemTime::now()),
        ),
        installed(
            "stock-pin",
            "0:1.0-1",
            &[],
            &["libfoo.so=1-64"],
            Some(SystemTime::now()),
        ),
    ]);
    let rows = decide(
        std::slice::from_ref(&candidate(&archive2, None)),
        &force_ctx(),
        &db,
    )
    .unwrap();
    assert_eq!(
        rendered(&rows),
        vec![
            format!(
                "foo refuse abi-soname {} foo libfoo.so 1-64 2-64",
                archive2.display()
            ),
            format!(
                "foo refuse abi-stock-pinner {} stock-pin libfoo.so=1-64",
                archive2.display()
            ),
        ]
    );
    assert_eq!(rows_rc(&rows), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn split_output_repairs_stage_under_the_recipe_id() {
    let dir = scratch("repair-key");
    // The provider archive moves libfoo.so's auto-version against the
    // installed surface.
    let archive = dir.join("foo-2.1-1-x86_64.pkg.tar.zst");
    write_archive(
        &archive,
        &[(
            ".PKGINFO",
            &pkginfo_body("foo", "2.1-1", &["libfoo.so=2-64"]),
        )],
    );
    // The linked consumer is the ELF-owning SPLIT output of recipe
    // `consumer-app` (pkgname `consumer-app-libs`): link truth names
    // pkgnames, the run order names recipe ids.
    let consumer_elf = dir.join("libconsumer.so.1");
    std::fs::write(&consumer_elf, elf64_with_needed("libfoo.so.1")).unwrap();
    let mut consumer = installed(
        "consumer-app-libs",
        "0:1.0-1",
        &[],
        &[],
        Some(SystemTime::now()),
    );
    // Link truth probes the owned file's bytes — the absolute owned path
    // routes the probe at this scratch file (the same shape
    // tests/abi-drift-install.sh records in its local-DB files entry).
    consumer.files = vec![consumer_elf.display().to_string()];
    let db = LocalDb::from_packages(vec![
        installed(
            "foo",
            "0:1.0-1",
            &["libfoo.so=1-64"],
            &[],
            Some(SystemTime::now()),
        ),
        consumer,
    ]);
    let recipe = dir.join("provider-recipe");
    std::fs::create_dir_all(&recipe).unwrap();
    let mut ctx = force_ctx();
    // The run-order remainder is recipe-id form (gsa-cli::build's hook);
    // the name→id map is the ONE boundary (rule 25(d)) resolving the
    // ELF-owning pkgname to its recipe id.
    ctx.later_installs = vec!["consumer-app".to_string()];
    ctx.recipe_of_name = std::collections::BTreeMap::from([
        ("consumer-app-libs".to_string(), "consumer-app".to_string()),
        ("consumer-app".to_string(), "consumer-app".to_string()),
    ]);
    // A later lane for another split cannot repair the linked library.
    ctx.workspace_names.insert("consumer-app-cli".to_string());
    let (blocked, repairs) = decide_with_repairs(
        std::slice::from_ref(&candidate(&archive, Some(&recipe))),
        &ctx,
        &db,
    )
    .unwrap();
    assert!(blocked.iter().any(|row| row.decision == Decision::Refuse));
    assert!(repairs.is_empty());
    ctx.workspace_names.insert("consumer-app-libs".to_string());
    let (rows, repairs) = decide_with_repairs(
        std::slice::from_ref(&candidate(&archive, Some(&recipe))),
        &ctx,
        &db,
    )
    .unwrap();
    assert_eq!(
        rendered(&rows),
        vec!["foo install ok repair consumer-app provider-recipe".to_string()],
        "in-run coverage plans the move clean and names the repair: {rows:?}"
    );
    assert_eq!(
        repairs,
        vec![("consumer-app".to_string(), "provider-recipe".to_string())],
        "the repair key is the RECIPE id (§E.3 gap-G1 <consumer-id>), never the ELF-owning pkgname"
    );
    let state = dir.join("state");
    stage_repair_markers(&state, &repairs).unwrap();
    assert!(
        state.join("abi-repair").join("consumer-app").exists(),
        "the marker must ride the recipe-id key prepare.rs's freshness gate reads"
    );
    assert!(
        !state.join("abi-repair").join("consumer-app-libs").exists(),
        "a pkgname-keyed marker is never written (the consume side cannot read it back)"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_consumer_install_consumes_the_marker_under_its_recipe_id() {
    let dir = scratch("repair-clear");
    let state = dir.join("state");
    // The marker the provider staged under the canonical key (§E.3 gap-G1
    // `<consumer-id>`) — the same key prepare.rs's freshness gate reads.
    let markers = state.join("abi-repair");
    std::fs::create_dir_all(&markers).unwrap();
    std::fs::write(markers.join("consumer-app"), "provider=libs-git\n").unwrap();
    let recipe_of_name = std::collections::BTreeMap::from([(
        "consumer-app-libs".to_string(),
        "consumer-app".to_string(),
    )]);
    // The consumer's own install lands: its ELF-owning output name resolves
    // to the RECIPE-id key, so the clear reads exactly the key the write
    // used — never a second key space (that is the marker leak).
    let key = repair_marker_key(&recipe_of_name, "consumer-app-libs");
    assert_eq!(key, "consumer-app");
    consume_repair_marker(&state, &key);
    assert!(
        !markers.join("consumer-app").exists(),
        "the consumer's install must consume the marker the freshness gate found"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn repair_marker_write_refuses_a_final_component_symlink_swap() {
    let dir = scratch("marker-gate");
    let state = dir.join("state");
    let markers = state.join("abi-repair");
    std::fs::create_dir_all(&markers).unwrap();
    let sentinel = dir.join("sentinel");
    std::fs::write(&sentinel, "kept\n").unwrap();
    std::os::unix::fs::symlink(&sentinel, markers.join("consumer-app")).unwrap();
    // rule 19 / §J.5: every state-file write goes through the fd-based
    // ownership gate (O_NOFOLLOW + fstat of the very fd written) — a
    // final-component symlink swap must abort the staging (fail closed
    // before pacman), never redirect the write into the swap target.
    let outcome = stage_repair_markers(
        &state,
        &[("consumer-app".to_string(), "libs-git".to_string())],
    );
    assert!(
        outcome.is_err(),
        "a swapped final component must refuse the marker write, never follow it"
    );
    assert_eq!(
        std::fs::read_to_string(&sentinel).unwrap(),
        "kept\n",
        "nothing may land through the swapped symlink"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn index_invalid_archives_never_install() {
    let dir = scratch("index-invalid");
    let state_dir = dir.join("state");
    let recipe = dir.join("recipe");
    std::fs::create_dir_all(&recipe).unwrap();
    std::fs::write(recipe.join(".SRCINFO"), "pkgbase = foo\npkgname = foo\n").unwrap();
    let archive = recipe.join("foo-1.0-1-x86_64.pkg.tar.zst");
    write_archive(
        &archive,
        &[(".PKGINFO", &pkginfo_body("foo", "1.0-1", &[]))],
    );

    // Register the honest bytes, then re-write the archive with different
    // (still parseable) content: the row no longer agrees with the bytes.
    let root = gsa_state::StateRoot::open(&state_dir).unwrap();
    let retention = gsa_state::Retention::from_records(&[]).unwrap();
    let mut err = Vec::new();
    gsa_state::register_instance(
        &root,
        "foo",
        std::slice::from_ref(&archive),
        &retention,
        &std::collections::BTreeSet::new(),
        None,
        &mut err,
    )
    .unwrap();
    write_archive(
        &archive,
        &[
            (".PKGINFO", &pkginfo_body("foo", "1.0-1", &[])),
            ("extra", b"x"),
        ],
    );

    let mut ctx = force_ctx();
    ctx.state_dir = Some(state_dir.clone());
    let rows = decide(
        std::slice::from_ref(&candidate(&archive, Some(&recipe))),
        &ctx,
        &LocalDb::default(),
    )
    .unwrap();
    assert_eq!(
        rendered(&rows),
        vec![format!("foo refuse index-invalid {}", archive.display())],
        "bytes that disagree with the index row never install (§J.4)"
    );
    assert_eq!(rows_rc(&rows), 1);

    // No row at all = the unregistered explicit-path case: it stands down.
    let fresh = recipe.join("foo-1.1-1-x86_64.pkg.tar.zst");
    write_archive(&fresh, &[(".PKGINFO", &pkginfo_body("foo", "1.1-1", &[]))]);
    let rows = decide(
        std::slice::from_ref(&candidate(&fresh, Some(&recipe))),
        &ctx,
        &LocalDb::default(),
    )
    .unwrap();
    assert_eq!(rendered(&rows), vec!["foo install ok".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_same_path_rebuild_installs_against_the_newest_index_row() {
    // §J.4's gate meets the retention budget: a hub (core) keeps TWO
    // instances, and a same-version rebuild writes a new row for the SAME
    // archive path — both rows stay live over one file. The stale first row
    // must never refuse the rebuilt bytes; only the newest registration
    // binds them (the 2026-10-28 load-sensitive toolchain-remediation race).
    let dir = scratch("index-rebind");
    let state_dir = dir.join("state");
    let recipe = dir.join("recipe");
    std::fs::create_dir_all(&recipe).unwrap();
    std::fs::write(recipe.join(".SRCINFO"), "pkgbase = foo\npkgname = foo\n").unwrap();
    let archive = recipe.join("foo-1.0-1-x86_64.pkg.tar.zst");

    let root = gsa_state::StateRoot::open(&state_dir).unwrap();
    let retention = gsa_state::Retention::from_records(&[TopologyRecord {
        id: RecipeId::new("foo").unwrap(),
        path: "packages/foo".to_string(),
        groups: vec![Group::Core],
        edges: vec![],
        tags: vec![],
        source_line: 1,
    }])
    .unwrap();
    let mut err = Vec::new();
    write_archive(
        &archive,
        &[(".PKGINFO", &pkginfo_body("foo", "1.0-1", &[]))],
    );
    gsa_state::register_instance(
        &root,
        "foo",
        std::slice::from_ref(&archive),
        &retention,
        &std::collections::BTreeSet::new(),
        None,
        &mut err,
    )
    .unwrap();
    write_archive(
        &archive,
        &[
            (".PKGINFO", &pkginfo_body("foo", "1.0-1", &[])),
            ("extra", b"x"),
        ],
    );
    let outcome = gsa_state::register_instance(
        &root,
        "foo",
        std::slice::from_ref(&archive),
        &retention,
        &std::collections::BTreeSet::new(),
        None,
        &mut err,
    )
    .unwrap();
    assert_eq!(outcome.rows[0].instance, 2);
    assert_eq!(
        gsa_state::BinpkgIndex::load(&root).unwrap().rows.len(),
        2,
        "budget N=2 keeps both same-path rows live — the stale row is the real hazard"
    );

    let mut ctx = force_ctx();
    ctx.state_dir = Some(state_dir.clone());
    let rows = decide(
        std::slice::from_ref(&candidate(&archive, Some(&recipe))),
        &ctx,
        &LocalDb::default(),
    )
    .unwrap();
    assert_eq!(
        rendered(&rows),
        vec!["foo install ok".to_string()],
        "the newest registration binds a rebuilt same-path archive (§J.4): a stale row must never refuse it"
    );
    assert_eq!(rows_rc(&rows), 0);
    let _ = std::fs::remove_dir_all(&dir);
}
#[test]
fn unreadable_pkginfo_always_refuses_and_never_probes() {
    let dir = scratch("unreadable");
    let garbage = dir.join("foo-1.0-1-x86_64.pkg.tar.zst");
    std::fs::write(&garbage, b"this is not a zstd tar archive").unwrap();

    // Names NOT establishable (no recipe dir, no .PKGINFO) → fail-closed.
    let rows = decide(
        std::slice::from_ref(&candidate(&garbage, None)),
        &force_ctx(),
        &LocalDb::default(),
    )
    .unwrap();
    assert_eq!(
        rendered(&rows),
        vec![format!("- refuse discover-failed {}", garbage.display())]
    );
    assert_eq!(rows_rc(&rows), 1);

    // Names establishable from the second authority → REFUSED, still never
    // probed. The skip this used to pin settled rc 0 "success" while nothing
    // installed — rule 71: an unreadable file is not an absent one (blind
    // review, 2026-11-11).
    let recipe = dir.join("recipe");
    std::fs::create_dir_all(&recipe).unwrap();
    std::fs::write(recipe.join(".SRCINFO"), "pkgbase = foo\npkgname = foo\n").unwrap();
    let garbage2 = recipe.join("foo-1.0-1-x86_64.pkg.tar.zst");
    std::fs::write(&garbage2, b"still not a zstd tar archive").unwrap();
    let rows = decide(
        std::slice::from_ref(&candidate(&garbage2, Some(&recipe))),
        &force_ctx(),
        &LocalDb::default(),
    )
    .unwrap();
    assert_eq!(
        rendered(&rows),
        vec![format!(
            "foo refuse unreadable-pkginfo {}",
            garbage2.display()
        )]
    );
    assert_eq!(rows_rc(&rows), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn empty_list_refuses_under_checked_and_noops_under_force() {
    let db = LocalDb::default();
    let rows = decide(&[], &checked_ctx(), &db).unwrap();
    assert_eq!(rendered(&rows), vec!["- refuse empty-list".to_string()]);
    assert_eq!(rows_rc(&rows), 1);

    let rows = decide(&[], &force_ctx(), &db).unwrap();
    assert_eq!(rendered(&rows), vec!["- noop empty-list".to_string()]);
    assert_eq!(rows_rc(&rows), 0);
}

#[test]
fn parked_subjects_are_never_probed() {
    let dir = scratch("parked");
    let archive = dir.join("foo-1.0-1-x86_64.pkg.tar.zst");
    write_archive(
        &archive,
        &[(".PKGINFO", &pkginfo_body("foo", "1.0-1", &[]))],
    );
    let mut ctx = force_ctx();
    ctx.parks = vec![("foo".to_string(), "waits-on-deferred".to_string())];
    let rows = decide(
        std::slice::from_ref(&candidate(&archive, None)),
        &ctx,
        &LocalDb::default(),
    )
    .unwrap();
    assert_eq!(
        rendered(&rows),
        vec!["foo parked waits-on-deferred".to_string()]
    );
    assert_eq!(rows_rc(&rows), 0, "parking is a deferral, not a refusal");

    // A parked subject's row is parked even when every other gate would
    // have spoken (here: the unreadable-pkginfo class).
    let recipe = dir.join("recipe");
    std::fs::create_dir_all(&recipe).unwrap();
    std::fs::write(recipe.join(".SRCINFO"), "pkgbase = foo\npkgname = foo\n").unwrap();
    let garbage = recipe.join("foo-2.0-1-x86_64.pkg.tar.zst");
    std::fs::write(&garbage, b"garbage").unwrap();
    let rows = decide(
        std::slice::from_ref(&candidate(&garbage, Some(&recipe))),
        &ctx,
        &LocalDb::default(),
    )
    .unwrap();
    assert_eq!(
        rendered(&rows),
        vec!["foo parked waits-on-deferred".to_string()]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ─── rc contract and mode parsing (§E.5, §D.1) ───────────────────────────────

#[test]
fn rows_rc_distinguishes_plans_from_refusals() {
    let ok = gsa_model::DecisionRow {
        subject: "foo".to_string(),
        decision: Decision::Install,
        reason: "ok".to_string(),
    };
    let refused = gsa_model::DecisionRow {
        subject: "foo".to_string(),
        decision: Decision::Refuse,
        reason: "pgo-instrumented foo.pkg.tar.zst".to_string(),
    };
    assert_eq!(rows_rc(&[ok.clone()]), 0);
    assert_eq!(rows_rc(&[ok, refused]), 1);
}

#[test]
fn decide_mode_rejects_unknown_words() {
    assert_eq!(decide_mode("checked").unwrap(), DecideMode::Checked);
    assert_eq!(decide_mode("force").unwrap(), DecideMode::Force);
    assert!(decide_mode("Checked").is_err());
    assert!(decide_mode("").is_err());
    assert!(decide_mode("nope").is_err());
}

// ─── discovery and the install step (rule 11's partial-set refusal) ──────────

#[test]
fn install_built_package_refuses_an_incomplete_output_set_pacman_free() {
    let dir = scratch("partial");
    let recipe = dir.join("recipe");
    std::fs::create_dir_all(&recipe).unwrap();
    std::fs::write(
        recipe.join(".SRCINFO"),
        "pkgbase = foo\npkgname = foo\npkgname = foo-docs\n",
    )
    .unwrap();
    write_archive(
        &recipe.join("foo-1.0-1-x86_64.pkg.tar.zst"),
        &[(".PKGINFO", &pkginfo_body("foo", "1.0-1", &[]))],
    );
    let run = InstallRun {
        origin: None,
        outputs: None,
        run_id: "fixture".into(),
        recipe_id: "fixture".into(),
        mode: DecideMode::Checked,
        state_dir: dir.join("state"),
        conf: Some(dir.join("pacman.conf")),
        pacman_args: Vec::new(),
        register_ignorepkg: false,
        later_installs: Vec::new(),
        recipe_of_name: Default::default(),
        workspace_names: Vec::new(),
        with: Vec::new(),
    };
    let built = install_built_package(&recipe, &run).unwrap();
    let (rows, outcome) = (built.rows, built.txn);
    assert!(
        outcome.is_none(),
        "a refused plan is pacman-free (rule 25(h))"
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].decision, Decision::Refuse);
    assert!(rows[0]
        .reason
        .starts_with(&format!("partial-set {} foo-docs", recipe.display())));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn install_built_package_refuses_a_mixed_version_set() {
    let dir = scratch("mixed");
    let recipe = dir.join("recipe");
    std::fs::create_dir_all(&recipe).unwrap();
    std::fs::write(
        recipe.join(".SRCINFO"),
        "pkgbase = foo\npkgname = foo\npkgname = foo-docs\n",
    )
    .unwrap();
    write_archive(
        &recipe.join("foo-1.0-1-x86_64.pkg.tar.zst"),
        &[(".PKGINFO", &pkginfo_body("foo", "1.0-1", &[]))],
    );
    write_archive(
        &recipe.join("foo-docs-2.0-1-any.pkg.tar.zst"),
        &[(".PKGINFO", &pkginfo_body("foo-docs", "2.0-1", &[]))],
    );
    let run = InstallRun {
        origin: None,
        outputs: None,
        run_id: "fixture".into(),
        recipe_id: "fixture".into(),
        mode: DecideMode::Force,
        state_dir: dir.join("state"),
        conf: Some(dir.join("pacman.conf")),
        pacman_args: Vec::new(),
        register_ignorepkg: false,
        later_installs: Vec::new(),
        recipe_of_name: Default::default(),
        workspace_names: Vec::new(),
        with: Vec::new(),
    };
    let built = install_built_package(&recipe, &run).unwrap();
    let (rows, outcome) = (built.rows, built.txn);
    assert!(outcome.is_none());
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].decision, Decision::Refuse);
    assert!(rows[0]
        .reason
        .starts_with(&format!("partial-set {} mixed-versions", recipe.display())));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn corrupt_committed_metadata_fails_discovery_instead_of_widening_the_set() {
    let dir = scratch("corrupt-srcinfo-discovery");
    let recipe = dir.join("recipe");
    std::fs::create_dir_all(&recipe).unwrap();
    // A committed `.SRCINFO` that cannot be parsed: its `pkgname` lines ARE
    // the expectation set, so reading it as "absent" would make every
    // readable archive eligible and the `partial-set` refusal unreachable.
    std::fs::write(
        recipe.join(".SRCINFO"),
        "pkgbase = foo\nnot a key = value\n",
    )
    .unwrap();
    write_archive(
        &recipe.join("foo-1.0-1-x86_64.pkg.tar.zst"),
        &[(".PKGINFO", &pkginfo_body("foo", "1.0-1", &[]))],
    );

    let error = discover_recipe(&recipe).expect_err("a corrupt .SRCINFO must not widen the set");
    assert!(error.contains("committed metadata"), "{error}");
    assert!(error.contains(".SRCINFO"), "{error}");

    // The unreadable shape (a directory where the file belongs) is the same
    // damage class and must not fall back to "no expectation" either.
    std::fs::remove_file(recipe.join(".SRCINFO")).unwrap();
    std::fs::create_dir_all(recipe.join(".SRCINFO")).unwrap();
    let error =
        discover_recipe(&recipe).expect_err("an unreadable .SRCINFO must not widen the set");
    assert!(error.contains("cannot read"), "{error}");
    assert!(error.contains(".SRCINFO"), "{error}");

    // The `-S` install entry propagates the same error (the caller renders
    // its `refuse discover-failed` row); nothing reaches pacman.
    let run = InstallRun {
        origin: None,
        outputs: None,
        run_id: "fixture".into(),
        recipe_id: "fixture".into(),
        mode: DecideMode::Checked,
        state_dir: dir.join("state"),
        conf: Some(dir.join("pacman.conf")),
        pacman_args: Vec::new(),
        register_ignorepkg: false,
        later_installs: Vec::new(),
        recipe_of_name: Default::default(),
        workspace_names: Vec::new(),
        with: Vec::new(),
    };
    let error = install_built_package(&recipe, &run)
        .expect_err("an unreadable committed .SRCINFO is discovery damage");
    assert!(error.contains("cannot read"), "{error}");
    assert!(error.contains(".SRCINFO"), "{error}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn corrupt_committed_metadata_refuses_the_qa_gate_instead_of_standing_down() {
    let dir = scratch("corrupt-srcinfo-qa");
    let recipe = dir.join("foo");
    std::fs::create_dir_all(&recipe).unwrap();
    std::fs::write(
        recipe.join(".SRCINFO"),
        "pkgbase = foo\nnot a key = value\n",
    )
    .unwrap();
    let archive = dir.join("foo-1.0-1-x86_64.pkg.tar.zst");
    write_archive(
        &archive,
        &[(".PKGINFO", &pkginfo_body("foo", "1.0-1", &[]))],
    );

    let rows = decide(
        std::slice::from_ref(&candidate(&archive, Some(&recipe))),
        &force_ctx(),
        &LocalDb::default(),
    )
    .unwrap();
    assert_eq!(rows.len(), 1, "one row per candidate: {rows:?}");
    assert_eq!(rows[0].decision, Decision::Refuse);
    assert_eq!(rows[0].subject, "foo");
    assert!(
        rows[0].reason.starts_with("discover-failed "),
        "the QA gate's unreadable-metadata class is discovery damage: {:?}",
        rows[0].reason
    );
    assert!(rows[0].reason.contains(".SRCINFO"), "{:?}", rows[0].reason);
    assert_eq!(rows_rc(&rows), 1, "a refusal plan is rc 1");

    // The unreadable shape stands down just as little.
    std::fs::remove_file(recipe.join(".SRCINFO")).unwrap();
    std::fs::create_dir_all(recipe.join(".SRCINFO")).unwrap();
    let rows = decide(
        std::slice::from_ref(&candidate(&archive, Some(&recipe))),
        &force_ctx(),
        &LocalDb::default(),
    )
    .unwrap();
    assert_eq!(rows.len(), 1, "one row per candidate: {rows:?}");
    assert_eq!(rows[0].decision, Decision::Refuse);
    assert!(
        rows[0].reason.starts_with("discover-failed ") && rows[0].reason.contains("cannot read"),
        "{:?}",
        rows[0].reason
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ─── the IgnorePkg rollback computation (rule 9's complement) ───────────────
// The `-U` path feeds the same computation its staged-swap shape: `keep`
// carries the skip (already-current) names AND the names whose archives
// LANDED, so a multi-wave partial success keeps exactly its landed
// registrations.

fn name_list(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

#[test]
fn rollback_registration_names_keeps_the_landed_waves_names() {
    // Multi-wave partial success: wave 1 landed (lib1, app1 — kept), wave 2
    // failed (lib2, app2), the leftover was held (solo), and a name shared
    // by a landed and a failed archive stays — it IS installed via the
    // landed one. Only the never-installed additions go back.
    assert_eq!(
        rollback_registration_names(
            &name_list(&["lib1", "app1", "shared", "lib2", "app2", "solo", "skipper"]),
            &name_list(&["lib1", "app1", "shared", "lib2", "app2", "solo"]),
            // keep = skip (already-current) ∪ landed waves
            &name_list(&["skipper", "lib1", "app1", "shared"]),
        ),
        name_list(&["lib2", "app2", "solo"])
    );
}

#[test]
fn rollback_registration_names_on_the_interrupt_set() {
    // Interrupt with nothing landed (the in-flight transaction was torn
    // down): every install-bearing added name goes back, while a skip
    // (already-current) name stays — it IS installed.
    assert_eq!(
        rollback_registration_names(
            &name_list(&["alpha", "alpha-out", "skipper"]),
            &name_list(&["alpha", "alpha-out"]),
            &name_list(&["skipper"]),
        ),
        name_list(&["alpha", "alpha-out"])
    );
}

// ─── version-ranked discovery (the wrong-skip fix) ──────────────────────────
//
// Selection ranks archives by canonical version first and breaks version ties
// (and unrankable pairs) by mtime: a same-version rebuild with a newer mtime
// must never shadow a higher-version archive into an `already-current` skip.
// Ranking resolves `vercmp` through PATH, so the fixtures whose outcome
// DEPENDS on version order hold `ENV_LOCK` against the one fixture that
// empties PATH — the others are deliberately fallback-invariant.

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn discovered_archives(found: &gsa_install::RecipeArchives) -> Vec<PathBuf> {
    found.candidates.iter().map(|c| c.archive.clone()).collect()
}

#[test]
fn discovery_ranks_by_version_before_mtime() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = scratch("version-rank");
    let recipe = dir.join("recipe");
    std::fs::create_dir_all(&recipe).unwrap();
    std::fs::write(recipe.join(".SRCINFO"), "pkgbase = foo\npkgname = foo\n").unwrap();
    // The 1.0-1 archive is the newer rebuild (mtime 200 vs 100): mtime order
    // picks it and the checked skip then fires against the installed 1.0-1,
    // shadowing the higher-version archive on disk (the wrong-skip).
    let low = recipe.join("foo-1.0-1-x86_64.pkg.tar.zst");
    write_archive(&low, &[(".PKGINFO", &pkginfo_body("foo", "1.0-1", &[]))]);
    set_mtime(&low, UNIX_EPOCH + Duration::from_secs(200));
    let high = recipe.join("foo-2.0-1-x86_64.pkg.tar.zst");
    write_archive(&high, &[(".PKGINFO", &pkginfo_body("foo", "2.0-1", &[]))]);
    set_mtime(&high, UNIX_EPOCH + Duration::from_secs(100));

    let found = discover_recipe(&recipe).unwrap();
    assert_eq!(
        discovered_archives(&found),
        vec![high.clone()],
        "the higher version must win over the newer-mtime shadow"
    );

    // Checked mode must INSTALL the version mismatch, never skip.
    let db = LocalDb::from_packages(vec![installed(
        "foo",
        "0:1.0-1",
        &[],
        &[],
        Some(SystemTime::now()),
    )]);
    let rows = decide(&found.candidates, &checked_ctx(), &db).unwrap();
    assert_eq!(rendered(&rows), vec!["foo install ok".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn discovery_reports_a_dangling_archive_symlink_as_unreadable() {
    // Rule 71 (round-2 audit, F-R2-B-04): `is_file()` answers false for a
    // dangling symlink, a symlink loop and an unreadable file alike, so
    // gating on it made a damaged archive look ABSENT — the very archive the
    // operator pointed at then reported as an empty list.
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = scratch("dangling-archive");
    let recipe = dir.join("recipe");
    std::fs::create_dir_all(&recipe).unwrap();
    std::fs::write(recipe.join(".SRCINFO"), "pkgbase = foo\npkgname = foo\n").unwrap();
    let dangling = recipe.join("foo-1.0-1-x86_64.pkg.tar.zst");
    std::os::unix::fs::symlink(dir.join("gone"), &dangling).unwrap();

    let found = discover_recipe(&recipe).unwrap();
    assert!(found.candidates.is_empty(), "nothing readable to install");
    assert_eq!(
        found
            .unreadable
            .iter()
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>(),
        vec![dangling.clone()],
        "the dangling archive must be reported, never skipped as absent"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn discovery_ranks_versions_numerically_not_lexically() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = scratch("version-lexical");
    let recipe = dir.join("recipe");
    std::fs::create_dir_all(&recipe).unwrap();
    std::fs::write(recipe.join(".SRCINFO"), "pkgbase = foo\npkgname = foo\n").unwrap();
    // 1.9 wins on mtime AND lexically (`9` > `1`); only vercmp order ranks
    // 1.10 above it — string order must never stand in for version order.
    let nine = recipe.join("foo-1.9-1-x86_64.pkg.tar.zst");
    write_archive(&nine, &[(".PKGINFO", &pkginfo_body("foo", "1.9-1", &[]))]);
    set_mtime(&nine, UNIX_EPOCH + Duration::from_secs(200));
    let ten = recipe.join("foo-1.10-1-x86_64.pkg.tar.zst");
    write_archive(&ten, &[(".PKGINFO", &pkginfo_body("foo", "1.10-1", &[]))]);
    set_mtime(&ten, UNIX_EPOCH + Duration::from_secs(100));

    let found = discover_recipe(&recipe).unwrap();
    assert_eq!(discovered_archives(&found), vec![ten]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn discovery_breaks_version_ties_by_the_newest_mtime() {
    let dir = scratch("version-tie");
    let recipe = dir.join("recipe");
    std::fs::create_dir_all(&recipe).unwrap();
    std::fs::write(recipe.join(".SRCINFO"), "pkgbase = foo\npkgname = foo\n").unwrap();
    // Same canonical version: the newest rebuild wins (rule 11's freshness
    // direction). Outcome is identical without vercmp, so no PATH lock.
    let x86 = recipe.join("foo-1.0-1-x86_64.pkg.tar.zst");
    write_archive(&x86, &[(".PKGINFO", &pkginfo_body("foo", "1.0-1", &[]))]);
    set_mtime(&x86, UNIX_EPOCH + Duration::from_secs(100));
    let any = recipe.join("foo-1.0-1-any.pkg.tar.zst");
    write_archive(&any, &[(".PKGINFO", &pkginfo_body("foo", "1.0-1", &[]))]);
    set_mtime(&any, UNIX_EPOCH + Duration::from_secs(200));

    let found = discover_recipe(&recipe).unwrap();
    assert_eq!(discovered_archives(&found), vec![any]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn discovery_keeps_split_outputs_of_one_version_together() {
    let dir = scratch("set-scoped");
    let recipe = dir.join("recipe");
    std::fs::create_dir_all(&recipe).unwrap();
    std::fs::write(
        recipe.join(".SRCINFO"),
        "pkgbase = foo\npkgname = foo\npkgname = foo-docs\n",
    )
    .unwrap();
    // A half-built 2.0-1 set (foo only) beside a complete 1.0-1 set carrying
    // the newer mtimes. Splicing foo-2.0-1 into the 1.0-1 pair manufactures a
    // `partial-set … mixed-versions` refusal where the mtime-ranked chooser
    // installed a coherent set: selection must stay set-scoped, one version's
    // split outputs together.
    let foo_20 = recipe.join("foo-2.0-1-x86_64.pkg.tar.zst");
    write_archive(&foo_20, &[(".PKGINFO", &pkginfo_body("foo", "2.0-1", &[]))]);
    set_mtime(&foo_20, UNIX_EPOCH + Duration::from_secs(300));
    let foo_10 = recipe.join("foo-1.0-1-x86_64.pkg.tar.zst");
    write_archive(&foo_10, &[(".PKGINFO", &pkginfo_body("foo", "1.0-1", &[]))]);
    set_mtime(&foo_10, UNIX_EPOCH + Duration::from_secs(100));
    let docs_10 = recipe.join("foo-docs-1.0-1-any.pkg.tar.zst");
    write_archive(
        &docs_10,
        &[(".PKGINFO", &pkginfo_body("foo-docs", "1.0-1", &[]))],
    );
    set_mtime(&docs_10, UNIX_EPOCH + Duration::from_secs(300));

    let found = discover_recipe(&recipe).unwrap();
    assert_eq!(
        discovered_archives(&found),
        vec![foo_10, docs_10],
        "the set-scoped choice: one version's outputs together"
    );
    assert!(!found.mixed_versions, "no new mixed-versions refusal");
    assert!(found.missing.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn discovery_without_vercmp_keeps_the_mtime_order() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = scratch("no-vercmp");
    let recipe = dir.join("recipe");
    std::fs::create_dir_all(&recipe).unwrap();
    std::fs::write(recipe.join(".SRCINFO"), "pkgbase = foo\npkgname = foo\n").unwrap();
    let low = recipe.join("foo-1.0-1-x86_64.pkg.tar.zst");
    write_archive(&low, &[(".PKGINFO", &pkginfo_body("foo", "1.0-1", &[]))]);
    set_mtime(&low, UNIX_EPOCH + Duration::from_secs(200));
    let high = recipe.join("foo-2.0-1-x86_64.pkg.tar.zst");
    write_archive(&high, &[(".PKGINFO", &pkginfo_body("foo", "2.0-1", &[]))]);
    set_mtime(&high, UNIX_EPOCH + Duration::from_secs(100));

    // PATH without vercmp: the rank degrades to mtime order, never to string
    // order (which would pick the 2.0-1 archive here).
    let empty_path = dir.join("path");
    std::fs::create_dir_all(&empty_path).unwrap();
    let saved = std::env::var_os("PATH");
    std::env::set_var("PATH", &empty_path);
    let found = discover_recipe(&recipe);
    match saved {
        Some(path) => std::env::set_var("PATH", path),
        None => std::env::remove_var("PATH"),
    }
    let found = found.unwrap();
    assert_eq!(
        discovered_archives(&found),
        vec![low],
        "without vercmp the chooser must keep the mtime order"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lib32_installed_provide_does_not_cover_64bit_consumer_needed() {
    let dir = scratch("elfclass-provide");
    let c = dir.join("c64-1.0-1-x86_64.pkg.tar.zst");
    let elf = elf64_with_needed("libcross.so.1");
    write_archive(
        &c,
        &[
            (".PKGINFO", &pkginfo_body("c64", "1.0-1", &[])),
            ("usr/lib/libc64.so", &elf),
        ],
    );
    let db = LocalDb::from_packages(vec![InstalledPackage {
        name: "lib32-cross".to_string(),
        version: "0:1.0-1".to_string(),
        base: None,
        desc: None,
        provides: vec!["libcross.so=1-32".to_string()],
        depends: Vec::new(),
        files: vec!["usr/lib32/libcross.so.1".to_string()],
        install_date: None,
    }]);
    let rows = decide(&[candidate(&c, None)], &checked_ctx(), &db).unwrap();
    assert!(
        rows.iter().any(|r| r.decision == Decision::Refuse
            && r.reason.contains("needed")
            && r.reason.contains("libcross.so.1")),
        "lib32 provide libcross.so=1-32 must NOT satisfy 64-bit usr/lib/libc64.so: {:?}",
        rendered(&rows)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dropping_all_sonames_still_engages_unreadable_localdb_fence() {
    let dir = scratch("drop-soname-unreadable");
    let db_root = dir.join("var/lib/pacman");
    let local = db_root.join("local");
    std::fs::create_dir_all(local.join("prov-1.0-1")).unwrap();
    std::fs::write(
        local.join("prov-1.0-1/desc"),
        "%NAME%\nprov\n%VERSION%\n1.0-1\n%PROVIDES%\nlibvanish.so=1-64\n",
    )
    .unwrap();
    std::fs::write(local.join("prov-1.0-1/files"), "%FILES%\n").unwrap();
    // Corrupt/unreadable second DB entry.
    std::fs::create_dir_all(local.join("broken-1.0-1")).unwrap();
    std::fs::write(local.join("broken-1.0-1/desc"), "%NAME%\n\n").unwrap();
    let db = LocalDb::load(&db_root).unwrap();
    assert!(!db.unreadable.is_empty());

    let p = dir.join("prov-2.0-1-x86_64.pkg.tar.zst");
    write_archive(&p, &[(".PKGINFO", &pkginfo_body("prov", "2.0-1", &[]))]);
    let rows = decide(&[candidate(&p, None)], &checked_ctx(), &db).unwrap();
    assert!(
        rows.iter().any(|r| r.decision == Decision::Refuse
            && r.reason.contains("abi-installed-view-unreadable")),
        "dropping all sonames from installed provider must trigger unreadable-db fence: {:?}",
        rendered(&rows)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn untrusted_candidate_still_reads_neighbor_srcinfo_as_name_authority() {
    // A direct `-U <archive-path>` is `recipe_trusted: false`, which must
    // gate ONLY the PKGBUILD "is instrumented" shortcut. The neighbour
    // `.SRCINFO` stays the second name authority (rule 9), so the
    // install-refusing `stale-ignorepkg` comparison still runs
    // (contract §E.4; round-2 audit F-R2-B-01).
    let dir = scratch("untrusted-srcinfo");
    let recipe = dir.join("direct");
    std::fs::create_dir_all(&recipe).unwrap();
    std::fs::write(
        recipe.join(".SRCINFO"),
        "pkgbase = direct\n\tpkgver = 1.0\n\tpkgrel = 1\n\tarch = x86_64\npkgname = direct\n",
    )
    .unwrap();
    let arc = recipe.join("direct-1.0-1-x86_64.pkg.tar.zst");
    write_archive(&arc, &[(".PKGINFO", &pkginfo_body("ghost", "1.0-1", &[]))]);
    let cand = Candidate {
        archive: arc.clone(),
        recipe_dir: Some(recipe),
        recipe_trusted: false,
    };
    let rows = decide(&[cand], &checked_ctx(), &LocalDb::default()).unwrap();
    assert!(
        rows.iter().any(|r| r.decision == Decision::Refuse
            && r.reason.starts_with("stale-ignorepkg ")
            && r.reason.ends_with("ghost not-declared")),
        "a direct -U archive must still compare against its neighbour .SRCINFO: {:?}",
        rendered(&rows)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn untrusted_candidate_with_corrupt_neighbor_srcinfo_refuses() {
    // Same read, fail-closed direction (AGENTS.md rule 71): metadata that
    // exists and cannot be parsed is BROKEN, never absent — the QA gate
    // cannot verify rule 9 and refuses rather than installing blind.
    let dir = scratch("untrusted-srcinfo-broken");
    let recipe = dir.join("direct");
    std::fs::create_dir_all(&recipe).unwrap();
    std::fs::write(recipe.join(".SRCINFO"), "this is invalid srcinfo\n").unwrap();
    let arc = recipe.join("direct-1.0-1-x86_64.pkg.tar.zst");
    write_archive(&arc, &[(".PKGINFO", &pkginfo_body("direct", "1.0-1", &[]))]);
    let cand = Candidate {
        archive: arc,
        recipe_dir: Some(recipe),
        recipe_trusted: false,
    };
    let rows = decide(&[cand], &checked_ctx(), &LocalDb::default()).unwrap();
    assert!(
        rows.iter()
            .any(|r| r.decision == Decision::Refuse && r.reason.starts_with("discover-failed ")),
        "a corrupt neighbour .SRCINFO is broken metadata, not absent: {:?}",
        rendered(&rows)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn untrusted_candidate_never_trusts_a_neighbor_pkgbuild_pgo_claim() {
    // The other half of `recipe_trusted`: a neighbour PKGBUILD saying "not
    // instrumented" must not stand the payload scan down for bytes that came
    // from anywhere (`F-INS-06`).
    let dir = scratch("untrusted-pgo");
    let recipe = dir.join("direct");
    std::fs::create_dir_all(&recipe).unwrap();
    std::fs::write(
        recipe.join("PKGBUILD"),
        "build() {\n  CFLAGS=\"$CFLAGS -fprofile-generate=/build/prof\"\n}\n",
    )
    .unwrap();
    let arc = recipe.join("direct-1.0-1-x86_64.pkg.tar.zst");
    let mut payload = b"\x7fELF noise ".to_vec();
    payload.extend_from_slice(b"/x/y.gcda");
    write_archive(
        &arc,
        &[
            (".PKGINFO", &pkginfo_body("direct", "1.0-1", &[])),
            ("usr/bin/direct", &payload),
        ],
    );
    let cand = Candidate {
        archive: arc,
        recipe_dir: Some(recipe),
        recipe_trusted: false,
    };
    let rows = decide(&[cand], &force_ctx(), &LocalDb::default()).unwrap();
    assert!(
        rows.iter()
            .any(|r| r.decision == Decision::Refuse && r.reason.starts_with("pgo-hit ")),
        "an untrusted neighbour PKGBUILD must not skip the payload scan: {:?}",
        rendered(&rows)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parked_candidate_does_not_satisfy_tx_names() {
    let dir = scratch("parked-tx-names");
    let p_arc = dir.join("prov-2.0-1-x86_64.pkg.tar.zst");
    write_archive(
        &p_arc,
        &[(
            ".PKGINFO",
            &pkginfo_body("prov", "2.0-1", &["libprov.so=2-64"]),
        )],
    );
    let c_arc = dir.join("cons-2.0-1-x86_64.pkg.tar.zst");
    write_archive(&c_arc, &[(".PKGINFO", &pkginfo_body("cons", "2.0-1", &[]))]);
    let c_elf = dir.join("libcons.so.1");
    std::fs::write(&c_elf, elf64_with_needed("libprov.so.1")).unwrap();

    let db = LocalDb::from_packages(vec![
        InstalledPackage {
            name: "prov".to_string(),
            version: "0:1.0-1".to_string(),
            base: None,
            desc: None,
            provides: vec!["libprov.so=1-64".to_string()],
            depends: Vec::new(),
            files: Vec::new(),
            install_date: None,
        },
        InstalledPackage {
            name: "cons".to_string(),
            version: "0:1.0-1".to_string(),
            base: None,
            desc: None,
            provides: Vec::new(),
            depends: vec!["prov".to_string()],
            files: vec![c_elf.display().to_string()],
            install_date: None,
        },
    ]);
    let mut ctx = checked_ctx();
    ctx.parks
        .push(("cons".to_string(), "waits-on-failed".to_string()));
    let rows = decide(
        &[candidate(&p_arc, None), candidate(&c_arc, None)],
        &ctx,
        &db,
    )
    .unwrap();
    assert!(
        rows.iter().any(|r| r.subject == "prov"
            && r.decision == Decision::Refuse
            && r.reason.contains("abi-consumer")),
        "parked consumer cons must not count as in_tx coverage for prov: {:?}",
        rendered(&rows)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn install_built_package_force_mode_refuses_unreadable_pkginfo() {
    let dir = scratch("force-unreadable-pkginfo");
    let recipe = dir.join("foo");
    std::fs::create_dir_all(&recipe).unwrap();
    std::fs::write(recipe.join(".SRCINFO"), "pkgbase = foo\npkgname = foo\n").unwrap();
    let conf = dir.join("pacman.conf");
    std::fs::create_dir_all(dir.join("db/local")).unwrap();
    std::fs::write(
        &conf,
        format!("[options]\nDBPath = {}\n", dir.join("db").display()),
    )
    .unwrap();
    // Corrupt gzip/zstd archive named after our expected package.
    std::fs::write(recipe.join("foo-1.0-1-x86_64.pkg.tar.zst"), b"not-zstd").unwrap();
    let run = InstallRun {
        origin: None,
        outputs: None,
        run_id: "fixture".into(),
        recipe_id: "fixture".into(),
        mode: DecideMode::Force,
        state_dir: dir.join("state"),
        conf: Some(conf),
        pacman_args: Vec::new(),
        register_ignorepkg: false,
        later_installs: Vec::new(),
        recipe_of_name: Default::default(),
        workspace_names: Vec::new(),
        with: Vec::new(),
    };
    let built = install_built_package(&recipe, &run).unwrap();
    let (rows, outcome) = (built.rows, built.txn);
    assert!(outcome.is_none(), "must refuse before pacman");
    assert!(
        rows.iter().any(|r| r.decision == Decision::Refuse),
        "Force mode must refuse unreadable .pkg.tar.zst instead of noop empty-list: {:?}",
        rendered(&rows)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unreadable_pkgbuild_fails_discovery_and_pgo_check() {
    use std::os::unix::fs::PermissionsExt;
    if gsa_model::state_gate::current_uid() == 0 {
        return;
    }
    let dir = scratch("unreadable-pkgbuild");
    let recipe = dir.join("pgo-hidden");
    std::fs::create_dir_all(&recipe).unwrap();
    let pkgbuild = recipe.join("PKGBUILD");
    std::fs::write(&pkgbuild, "pkgname=pgo-hidden\npkgver=1\n").unwrap();
    std::fs::set_permissions(&pkgbuild, std::fs::Permissions::from_mode(0o000)).unwrap();

    // Missing .SRCINFO -> discover_recipe must error reading chmod-000 PKGBUILD.
    let err = discover_recipe(&recipe).unwrap_err();
    assert!(
        err.contains("PKGBUILD")
            || err.contains("Permission denied")
            || err.contains("cannot read"),
        "expected read error for unreadable PKGBUILD: {err}"
    );

    // With .SRCINFO present -> decide must refuse when PKGBUILD is unreadable.
    std::fs::write(
        recipe.join(".SRCINFO"),
        "pkgbase = pgo-hidden\npkgname = pgo-hidden\n",
    )
    .unwrap();
    let arc = recipe.join("pgo-hidden-1.0-1-x86_64.pkg.tar.zst");
    write_archive(
        &arc,
        &[(".PKGINFO", &pkginfo_body("pgo-hidden", "1.0-1", &[]))],
    );
    let rows = decide(
        &[candidate(&arc, Some(&recipe))],
        &checked_ctx(),
        &LocalDb::default(),
    )
    .unwrap();
    assert!(
        rows.iter().any(|r| r.decision == Decision::Refuse),
        "unreadable PKGBUILD must refuse PGO check instead of silently passing: {:?}",
        rendered(&rows)
    );

    std::fs::set_permissions(&pkgbuild, std::fs::Permissions::from_mode(0o644)).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn discovery_skips_a_fifo_that_would_hang_the_open() {
    // Round-3 audit (STD-R3-04): widening `is_file()` to `!is_dir()` admitted
    // FIFOs, sockets and device nodes. `open(2)` on a writer-less FIFO BLOCKS
    // forever, so one misnamed special file in PKGDEST hung the whole plan
    // (measured: a bare `exec 3<input-fifo` never returns). A special file is
    // not a damaged archive — it is not an archive — so it is skipped, while
    // the dangling symlink above stays reportable.
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = scratch("fifo-archive");
    let recipe = dir.join("recipe");
    std::fs::create_dir_all(&recipe).unwrap();
    std::fs::write(recipe.join(".SRCINFO"), "pkgbase = foo\npkgname = foo\n").unwrap();
    let fifo = recipe.join("foo-1.0-1-x86_64.pkg.tar.zst");
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    assert!(made, "mkfifo must be available for this probe");

    // The call must RETURN: before the fix it blocked here forever.
    let found = discover_recipe(&recipe).unwrap();
    assert!(
        found.candidates.is_empty(),
        "a FIFO is not an installable archive: {:?}",
        found.candidates
    );
    assert!(
        found.unreadable.is_empty(),
        "a special file is not a DAMAGED archive: {:?}",
        found.unreadable
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #6: `--with` is the ONLY coverage an installed out-of-tree package
/// can have. Without it the pinner strands the move; with it the plan is
/// clean, and the caller must add that archive to the same transaction
/// (`Plan::with_used`, observed through the install step's argv).
#[test]
fn a_with_archive_covers_an_out_of_tree_pinner() {
    let dir = scratch("with-cover");
    let provider = dir.join("foo-2.1-1-x86_64.pkg.tar.zst");
    write_archive(
        &provider,
        &[
            (
                ".PKGINFO",
                &pkginfo_body("foo", "2.1-1", &["libfoo.so=2-64"]),
            ),
            ("usr/lib/libfoo.so.2", &elf64_with_needed("libc.so.6")),
        ],
    );
    let stock = dir.join("stock-pin-2.0-1-x86_64.pkg.tar.zst");
    write_archive(
        &stock,
        &[
            (".PKGINFO", &pkginfo_body("stock-pin", "2.0-1", &[])),
            ("usr/lib/libstock.so", &elf64_with_needed("libfoo.so.2")),
        ],
    );
    let db = LocalDb::from_packages(vec![
        installed(
            "foo",
            "0:1.0-1",
            &["libfoo.so=1-64"],
            &[],
            Some(SystemTime::now()),
        ),
        installed(
            "stock-pin",
            "0:1.0-1",
            &[],
            &["libfoo.so=1-64"],
            Some(SystemTime::now()),
        ),
    ]);
    // Without the member: the refusal stands.
    let refused = decide(
        std::slice::from_ref(&candidate(&provider, None)),
        &force_ctx(),
        &db,
    )
    .unwrap();
    assert_eq!(
        refused.iter().map(|r| r.render()).collect::<Vec<_>>(),
        vec![
            format!(
                "foo refuse abi-soname {} foo libfoo.so 1-64 2-64",
                provider.display()
            ),
            format!(
                "foo refuse abi-stock-pinner {} stock-pin libfoo.so=1-64",
                provider.display()
            ),
        ]
    );
    // With it: transaction membership covers, and the archive's own bytes
    // resolve against what the transaction ships.
    let with = vec![gsa_install::WithArchive::load(&stock).unwrap()];
    let mut ctx = force_ctx();
    ctx.with = with;
    let covered = decide(std::slice::from_ref(&candidate(&provider, None)), &ctx, &db).unwrap();
    assert_eq!(
        covered.iter().map(|r| r.render()).collect::<Vec<_>>(),
        vec!["foo install ok".to_string()],
        "the stock upgrade is a transaction member, not a promise"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A split archive's `pkgbase` is not a transaction member: `pacman -U`
/// installs the one `pkgname` it carries, so naming `lib32-sndio` must never
/// cover the installed 64-bit `sndio` of the same `pkgbase` (round-3 review
/// 2026-11-20).
#[test]
fn a_split_output_does_not_cover_its_pkgbase() {
    let dir = scratch("with-split");
    let provider = dir.join("foo-2.1-1-x86_64.pkg.tar.zst");
    write_archive(
        &provider,
        &[(
            ".PKGINFO",
            &pkginfo_body("foo", "2.1-1", &["libfoo.so=2-64"]),
        )],
    );
    let sibling = dir.join("lib32-sndio-2.0-1-x86_64.pkg.tar.zst");
    write_archive(
        &sibling,
        &[
            (
                ".PKGINFO",
                b"pkgbase = sndio\npkgname = lib32-sndio\npkgver = 2.0-1\narch = x86_64\n",
            ),
            ("usr/lib32/libsndio.so.9", &elf64_with_needed("libc.so.6")),
        ],
    );
    let db = LocalDb::from_packages(vec![
        installed(
            "foo",
            "0:1.0-1",
            &["libfoo.so=1-64"],
            &[],
            Some(SystemTime::now()),
        ),
        installed(
            "sndio",
            "0:1.0-1",
            &[],
            &["libfoo.so=1-64"],
            Some(SystemTime::now()),
        ),
    ]);
    // Ordinary candidate coverage must match the --with path below.
    let rows = decide(
        &[candidate(&provider, None), candidate(&sibling, None)],
        &force_ctx(),
        &db,
    )
    .unwrap();
    assert!(rows
        .iter()
        .any(|row| row.render().contains("abi-stock-pinner") && row.render().contains(" sndio ")));
    let mut ctx = force_ctx();
    ctx.with = vec![gsa_install::WithArchive::load(&sibling).unwrap()];
    let rendered: Vec<String> =
        decide(std::slice::from_ref(&candidate(&provider, None)), &ctx, &db)
            .unwrap()
            .iter()
            .map(|r| r.render())
            .collect();
    assert!(
        rendered
            .iter()
            .any(|row| row.contains("abi-stock-pinner") && row.contains(" sndio ")),
        "a sibling archive covered its pkgbase: {rendered:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The added bytes are verified, never trusted: a stock archive that still
/// links the generation this transaction removes is refused, because the
/// installed DB would otherwise "resolve" it right up to the moment its
/// file disappears.
#[test]
fn a_stale_with_archive_is_refused_by_name() {
    let dir = scratch("with-stale");
    let provider = dir.join("foo-2.1-1-x86_64.pkg.tar.zst");
    write_archive(
        &provider,
        &[(
            ".PKGINFO",
            &pkginfo_body("foo", "2.1-1", &["libfoo.so=2-64"]),
        )],
    );
    let stale = dir.join("stock-pin-1.0-1-x86_64.pkg.tar.zst");
    write_archive(
        &stale,
        &[
            (".PKGINFO", &pkginfo_body("stock-pin", "1.0-1", &[])),
            ("usr/lib/libstock.so", &elf64_with_needed("libfoo.so.1")),
        ],
    );
    let db = LocalDb::from_packages(vec![
        installed(
            "foo",
            "0:1.0-1",
            &["libfoo.so=1-64"],
            &[],
            Some(SystemTime::now()),
        ),
        installed(
            "stock-pin",
            "0:1.0-1",
            &[],
            &["libfoo.so=1-64"],
            Some(SystemTime::now()),
        ),
    ]);
    let mut ctx = force_ctx();
    ctx.with = vec![gsa_install::WithArchive::load(&stale).unwrap()];
    let rows = decide(std::slice::from_ref(&candidate(&provider, None)), &ctx, &db).unwrap();
    let rendered: Vec<String> = rows.iter().map(|r| r.render()).collect();
    assert!(
        rendered.iter().any(|row| row.contains("with-unresolved")
            && row.contains("stock-pin-1.0-1-x86_64.pkg.tar.zst")),
        "a stale member must be refused by name: {rendered:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
