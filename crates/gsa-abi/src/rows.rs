//! The install seam's ABI refusal rows (contract §E.3) — the subsystem's
//! computation behind `gsa-install`'s decision pipeline. The row vocabulary
//! is FROZEN: `refuse abi-soname …`, `refuse abi-consumer …`,
//! `refuse abi-stock-pinner …`, and the under-coverage class
//! `refuse abi-consumer-uncovered …` (§E.3). Gates never render and never
//! execute; they compute typed rows the seam folds into its one plan.
//!
//! The computations themselves (provide drift, link truth, stock pinners)
//! moved here verbatim from `gsa-install::gates` so the state crate, the
//! install seam and the wave planner share ONE implementation.

use std::collections::BTreeSet;

use gsa_model::{Decision, DecisionRow};

use crate::provides::{provide_covers, provide_name, stock_name};
use crate::view::{path_class, ElfClass, InstalledView};

/// One installed bare-soname provide that disappears or version-moves in a
/// build (fish `abi_provide_refusals`' per-archive diff).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drift {
    /// The ARCHIVE's pkgname (the surface's home).
    pub pkgname: String,
    /// The provide name (`libfoo.so`).
    pub name: String,
    /// The installed auto-version (`1-64`), `-` when the entry is bare.
    pub inst_ver: String,
    /// The built auto-version; `None` = the provide disappears entirely.
    pub built_ver: Option<String>,
}

fn ver_of(entry: &str) -> String {
    match entry.split_once('=') {
        Some((_, v)) if !v.trim().is_empty() => v.trim().to_string(),
        _ => "-".to_string(),
    }
}

/// The bare-soname provide drift of one build against the installed view:
/// compare the archive's `.PKGINFO` provides against the installed provides
/// of the same pkgname — or of its stock counterpart when the pkgname is not
/// installed (a Stock→house swap MOVES the surface, run #31). Nothing
/// installed for either name means nothing can disappear (a true fresh
/// install). Only bare `*.so` provide names are compared (makepkg
/// auto-versions them; rule 25(a)).
pub fn provide_drift(pkgname: &str, built_provides: &[String], view: &InstalledView) -> Vec<Drift> {
    let installed: Vec<String> = match view.get(pkgname) {
        Some(pkg) => pkg.provides.clone(),
        None => {
            let stock = stock_name(pkgname);
            if stock == pkgname {
                return Vec::new();
            }
            match view.get(&stock) {
                Some(pkg) => pkg.provides.clone(),
                None => return Vec::new(),
            }
        }
    };
    let mut drift = Vec::new();
    for entry in &installed {
        let name = provide_name(entry);
        if !name.ends_with(".so") {
            continue;
        }
        let inst_ver = ver_of(entry);
        let built = built_provides.iter().find(|b| provide_name(b) == name);
        match built {
            None => drift.push(Drift {
                pkgname: pkgname.to_string(),
                name: name.to_string(),
                inst_ver,
                built_ver: None,
            }),
            Some(b) => {
                let built_ver = ver_of(b);
                if built_ver != inst_ver {
                    drift.push(Drift {
                        pkgname: pkgname.to_string(),
                        name: name.to_string(),
                        inst_ver,
                        built_ver: Some(built_ver),
                    });
                }
            }
        }
    }
    drift
}

/// The SONAME-surface drift of one build against the installed package (or
/// its stock counterpart): every `DT_SONAME` the INSTALLED payload shipped
/// that the new archive no longer ships.
///
/// `provide_drift` alone cannot see this: a recipe that declares no
/// `provides=` still moves `libfoo.so.1` → `libfoo.so.2`, and the install
/// gate then stood down — a live consumer was left linked against a soname
/// that disappeared (blind-review finding, 2026-11-11, rc 0 and a 127 for
/// the consumer). Shipped bytes are the truth (rule 25(c)); feeds the same
/// link-truth refusal as a provide move.
pub fn soname_drift(pkgname: &str, shipped: &[String], view: &InstalledView) -> Vec<Drift> {
    let installed = match view.get(pkgname) {
        Some(pkg) => pkg,
        None => {
            let stock = stock_name(pkgname);
            if stock == pkgname {
                return Vec::new();
            }
            match view.get(&stock) {
                Some(pkg) => pkg,
                None => return Vec::new(),
            }
        }
    };
    let mut drift = Vec::new();
    for file in &installed.files {
        // Only a package's OWN payload can move a soname. A dev split ships
        // `libelf.so.1` as a SYMLINK into the sibling runtime package's real
        // library (elfutils-git's libelf-git): `read_elf` follows the link and
        // reports the sibling's SONAME, while `members_with_dynamic` over the
        // new archive reads symlink entries as link text and finds no ELF — so
        // an unchanged, correctly shared library looked like a vanished soname
        // and refused every rebuild (2026-11-13 wall). A symlink ships no
        // bytes, so it is not part of the shipped-SONAME surface.
        if std::fs::symlink_metadata(view.probe_path(file))
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            continue;
        }
        let Some(bytes) = view.read_elf(file) else {
            continue;
        };
        let Some(soname) = gsa_recipe::elf::soname(&bytes) else {
            continue;
        };
        if shipped.iter().any(|name| name == &soname) {
            continue;
        }
        if drift.iter().any(|d: &Drift| d.name == soname) {
            continue;
        }
        drift.push(Drift {
            pkgname: pkgname.to_string(),
            name: soname,
            inst_ver: "-".to_string(),
            built_ver: None,
        });
    }
    drift
}

fn elf_home(path: &str) -> bool {
    path.starts_with("usr/lib")
        || path.starts_with("usr/libexec")
        || path.starts_with("usr/bin")
        || path.starts_with("usr/sbin")
        || path.contains(".so")
}

/// The ELF-class tag of a makepkg auto-version (`79-64` → 64-bit,
/// `zbar.so-64` → 64-bit, `1-32` → 32-bit). `None` when the version does not
/// end in a class tag (hand-versioned shapes scope by version only).
fn entry_class(ver: &str) -> Option<ElfClass> {
    match ver.rsplit('-').next() {
        Some("64") => Some(ElfClass::X64),
        Some("32") => Some(ElfClass::X32),
        _ => None,
    }
}

/// Link truth (rule 25(c)/(d)): the INSTALLED packages whose ELF outputs
/// `DT_NEEDED` a provide ENTRY the provider dropped or version-moved. The
/// match is the ONE resolution matcher (`provide_covers`) scoped to the
/// moved entry's generation and ELF class — a stem-prefix match is NOT
/// enough: `libicuuc.so.78` must not count as affected by a
/// `libicuuc.so=79-64 → 80-64` move (2026-10-30 icu-git wall), nor a
/// `usr/lib32` need a 64-bit provide (class truth, 2026-10-22).
/// Name/graph reachability is never consulted — naming a provider is not
/// linking it. Owned files in ELF homes (or ELF-shaped names) are probed
/// through the view root; a missing file is skipped.
pub fn linked_consumers(view: &InstalledView, affected: &[Drift]) -> Vec<String> {
    if affected.is_empty() {
        return Vec::new();
    }
    let mut out: BTreeSet<String> = BTreeSet::new();
    for pkg in view.packages() {
        for file in &pkg.files {
            if !elf_home(file) {
                continue;
            }
            let Some(bytes) = view.read_elf(file) else {
                continue;
            };
            let class = path_class(file);
            let needed = gsa_recipe::elf::needed_libs(&bytes);
            if needed.iter().any(|n| {
                affected.iter().any(|d| {
                    if entry_class(&d.inst_ver).is_some_and(|want| want != class) {
                        return false;
                    }
                    if d.inst_ver == "-" {
                        // A `.so` file with no SONAME gets no auto-version
                        // to scope by — fail toward coverage for its family
                        // (the ver-less provide's own semantics, the ONE
                        // matcher).
                        return provide_covers(&d.name, n);
                    }
                    provide_covers(&format!("{}={}", d.name, d.inst_ver), n)
                })
            }) {
                out.insert(pkg.name.clone());
                break;
            }
        }
    }
    out.into_iter().collect()
}

/// Stock-side pinners (fish `abi_local_depend_rows`): every installed
/// package declaring a `Depends` that pins the MOVING provide entry — the
/// pin pacman will enforce at transaction time before any in-run repair
/// could run. The scope is the ENTRY, not just its name (rule 25(c)'s
/// generation and class truth — the `linked_consumers` wall's twin):
/// `libicuuc.so=78-32` does not pin the `libicuuc.so=79-64 → 80-64` move.
/// A versioned pin matches only the exact generation that is vanishing; a
/// bare shape (`X`, `X.so`) has no version to scope by and stays a pinner
/// (fail closed — it is the shape that breaks when the provide is removed).
pub fn stock_pinners(view: &InstalledView, affected: &[Drift]) -> Vec<(String, String)> {
    if affected.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<(String, String)> = Vec::new();
    for pkg in view.packages() {
        for dep in &pkg.depends {
            let name = provide_name(dep);
            let dep_ver = ver_of(dep);
            for d in affected {
                if d.name != name {
                    continue;
                }
                if dep_ver == "-" || dep_ver == d.inst_ver {
                    out.push((pkg.name.clone(), dep.clone()));
                    break;
                }
            }
        }
    }
    out
}

/// The ABI gate's outcome for one drifted candidate (rule 25(d); fish
/// `abi_provide_refusals`): the refusal rows plus the in-run repair targets.
#[derive(Clone, Debug, Default)]
pub struct AbiGate {
    /// The refusal rows — EMPTY when nothing is stranded: the provide move
    /// lands with every exposure covered (the abi-soname rows are refusal
    /// rows and never ride a clean plan).
    pub rows: Vec<DecisionRow>,
    /// Consumers the run itself rebuilds and reinstalls later
    /// (`DecisionContext.later_installs`) — canonical RECIPE-ID keys (§E.3
    /// gap-G1 `<consumer-id>`), deduped across split outputs of one recipe.
    /// The provider's plan row carries `repair <consumer> <provider-id>`
    /// detail in its open REASON and the provider's install stages the
    /// forced-rebuild marker under that same key (§E.3 gap-G1 amendment) —
    /// repairs ride the plan even alongside refusals.
    pub repairs: Vec<String>,
    /// Installed names covered by a repo archive the operator put in THIS
    /// transaction (`--with`), in the order the gate met them: the archives
    /// the caller must add to its one `pacman -U` so the coverage it granted
    /// is real (§E.3 2026-11-20 amendment). Empty when no `--with` name was
    /// needed.
    pub with_members: Vec<String>,
    /// Out-of-tree names this refusal stands on (uncovered consumers and
    /// stock pinners, deduped) — the population the caller may offer as
    /// `abi-stock-upgrade` hints. Empty on a clean plan.
    pub stranded: Vec<String>,
}

/// The transaction-membership inputs of the gate — every name this `pacman
/// -U` invocation installs. `tx_names` are the plan's own archives;
/// `with_names` are repo archives the operator named (`--with`). Both are
/// ONE coverage class (§E.3 2026-11-20 amendment) carried with provenance:
/// the gate's coverage test is over the union, while `with_members` needs to
/// know which names it granted so the caller can transact exactly those.
/// `later_installs` stays separate: it is in-run repair, not membership.
pub struct Coverage<'a> {
    pub tx_names: &'a [String],
    pub with_names: &'a [String],
    pub later_installs: &'a [String],
    pub recipe_of_name: &'a std::collections::BTreeMap<String, String>,
    pub workspace: &'a std::collections::BTreeSet<String>,
}

/// The ABI gate's rows for one drifted candidate (the shapes the fixtures
/// pin): `abi-soname` per drifted provide plus `abi-consumer` per uncovered
/// linked consumer and `abi-stock-pinner` per uncovered out-of-tree pinner —
/// and ONLY while something is uncovered ("the refusal is conditional"):
/// coverage by the transaction (`tx_names`) or in-run repair
/// (`later_installs`, rule 25(d)) plans the move clean.
///
/// `recipe_of_name` is the ONE key-space boundary (§E.3 gap-G1
/// `<consumer-id>`): link truth names installed pkgnames (split outputs
/// included) while `later_installs` names recipe ids, so every consumer
/// resolves to its owning recipe id here — the marker file name, prepare's
/// freshness-gate lookup, the post-install clear and the later_installs
/// coverage check below all compare in that same key. An unresolvable name
/// stays itself: the marker key is then the name this seam CAN name, never
/// a dropped repair (fail closed).
///
/// Class split (fish's split rule): a pinner whose name is a workspace
/// recipe OUTPUT stays with the consumer logic — out-of-tree pinners alone
/// are `abi-stock-pinner`, and their coverage is transaction membership
/// ONLY (in-run repair structurally cannot rebuild an out-of-tree package).
pub fn abi_refusal_rows(
    subject: &str,
    archive: &str,
    drift: &[Drift],
    view: &InstalledView,
    coverage: &Coverage<'_>,
) -> AbiGate {
    let in_tx = |name: &str| coverage.tx_names.iter().any(|t| t == name);
    let in_with = |name: &str| coverage.with_names.iter().any(|t| t == name);
    let in_run = |name: &str| coverage.later_installs.iter().any(|t| t == name);
    let canon = |name: &str| -> String {
        coverage
            .recipe_of_name
            .get(name)
            .cloned()
            .unwrap_or_else(|| name.to_string())
    };
    // Consumer class (link truth): covered by the transaction, or repaired
    // in-run (F1: "coverage = same transaction OR later in-run install for
    // consumers"); anything else strands the move. The coverage check runs
    // in the canonical key space, matching the key the repair marker — and
    // its consume side — use.
    let mut uncovered: Vec<String> = Vec::new();
    let mut repairs: Vec<String> = Vec::new();
    let mut with_members: Vec<String> = Vec::new();
    for consumer in linked_consumers(view, drift) {
        if in_tx(&consumer) {
            continue;
        }
        if in_with(&consumer) {
            if !with_members.contains(&consumer) {
                with_members.push(consumer);
            }
            continue;
        }
        let key = canon(&consumer);
        // A later base can only repair outputs that will actually install.
        if coverage.workspace.contains(&consumer) && in_run(&key) {
            if !repairs.contains(&key) {
                repairs.push(key);
            }
            continue;
        }
        uncovered.push(consumer);
    }
    // Stock-pinner class: out-of-tree declared pinners only, uncovered
    // unless they ride THIS transaction. A name already in the consumer
    // class is never double-rowed. A `--with` upgrade of the pinner is
    // coverage too — the new archive's own Depends are verified against the
    // moved provide by the caller (`--with` pin check), never assumed here.
    let pinners: Vec<(String, String)> = stock_pinners(view, drift)
        .into_iter()
        .filter(|(pinner, _)| !coverage.workspace.contains(pinner))
        .filter(|(pinner, _)| !in_tx(pinner))
        .filter(|(pinner, _)| !uncovered.iter().any(|c| c == pinner))
        .filter(|(pinner, _)| {
            if in_with(pinner) {
                if !with_members.contains(pinner) {
                    with_members.push(pinner.clone());
                }
                return false;
            }
            true
        })
        .collect();

    let mut rows: Vec<DecisionRow> = Vec::new();
    if !uncovered.is_empty() || !pinners.is_empty() {
        for d in drift {
            rows.push(DecisionRow {
                subject: subject.to_string(),
                decision: Decision::Refuse,
                reason: format!(
                    "abi-soname {archive} {} {} {} {}",
                    d.pkgname,
                    d.name,
                    d.inst_ver,
                    d.built_ver.clone().unwrap_or_else(|| "-".to_string())
                ),
            });
        }
        for consumer in &uncovered {
            rows.push(DecisionRow {
                subject: subject.to_string(),
                decision: Decision::Refuse,
                reason: format!("abi-consumer {archive} {consumer}"),
            });
        }
        for (pinner, dep) in &pinners {
            rows.push(DecisionRow {
                subject: subject.to_string(),
                decision: Decision::Refuse,
                reason: format!("abi-stock-pinner {archive} {pinner} {dep}"),
            });
        }
    }
    let mut stranded: Vec<String> = uncovered
        .iter()
        .chain(pinners.iter().map(|(name, _)| name))
        .filter(|name| !coverage.workspace.contains(*name))
        .cloned()
        .collect();
    stranded.dedup();
    AbiGate {
        rows,
        repairs,
        with_members,
        stranded,
    }
}

/// One under-coverage refusal row (§E.3 `abi-consumer-uncovered`): the
/// moving provider's rebuild wave names a consumer this run cannot build or
/// transact. Fail-closed, named per consumer.
pub fn abi_uncovered_row(provider: &str, consumer: &str) -> DecisionRow {
    DecisionRow {
        subject: consumer.to_string(),
        decision: Decision::Refuse,
        reason: format!("abi-consumer-uncovered {provider}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::InstalledPkg;

    fn pkg(name: &str, provides: &[&str], depends: &[&str], files: &[&str]) -> InstalledPkg {
        InstalledPkg {
            name: name.to_string(),
            version: "0:1.0.0-1".to_string(),
            provides: provides.iter().map(|s| s.to_string()).collect(),
            depends: depends.iter().map(|s| s.to_string()).collect(),
            files: files.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn drift_sees_disappearing_and_version_moving_provides() {
        let view = InstalledView::new([pkg(
            "abipkg",
            &["libfoo.so=1-64", "libstay.so=1-64"],
            &[],
            &[],
        )]);
        // libfoo.so version-moves AND libstay.so disappears from the build.
        let built = vec!["libfoo.so=2-64".to_string()];
        let drift = provide_drift("abipkg", &built, &view);
        assert_eq!(drift.len(), 2, "libfoo.so version-moved AND one vanished");
        let moved = drift.iter().find(|d| d.name == "libfoo.so").unwrap();
        assert_eq!(
            (moved.inst_ver.as_str(), moved.built_ver.as_deref()),
            ("1-64", Some("2-64"))
        );
        // A fresh install with nothing installed has no drift (rule: no
        // surface can disappear).
        assert!(provide_drift("fresh", &built, &view).is_empty());
    }

    /// A recipe that declares NO `provides=` still moves its soname: the
    /// shipped-bytes surface is the truth, and the gate must see it
    /// (2026-11-11 blind review: a live consumer was left on a soname that
    /// disappeared, rc 0).
    #[test]
    fn soname_drift_sees_a_move_the_provides_cannot() {
        let dir = std::env::temp_dir().join(format!("gsa-abi-soname-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("usr/lib")).unwrap();
        std::fs::write(
            dir.join("usr/lib/libgreet.so.1"),
            crate::test_support::elf64(Some("libgreet.so.1"), &[]),
        )
        .unwrap();
        let view = InstalledView::with_root(
            dir.clone(),
            [pkg("libgreet", &[], &[], &["usr/lib/libgreet.so.1"])],
        );

        // The new build ships `libgreet.so.2` only.
        let drift = soname_drift("libgreet", &["libgreet.so.2".to_string()], &view);
        assert_eq!(
            drift.len(),
            1,
            "the vanished soname is the drift: {drift:?}"
        );
        assert_eq!(drift[0].name, "libgreet.so.1");

        // The same soname still shipped, or nothing installed: no drift.
        assert!(soname_drift("libgreet", &["libgreet.so.1".to_string()], &view).is_empty());
        assert!(soname_drift("notinstalled", &[], &view).is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A dev split that ships only SYMLINKS into a sibling package's real
    /// library has no soname surface of its own: the sibling owns the bytes,
    /// and the new archive never carried an ELF for the link to point at. The
    /// gate used to follow the link, read the sibling's SONAME, and refuse an
    /// unchanged library on every rebuild (2026-11-13 elfutils-git wall).
    #[test]
    fn soname_drift_ignores_a_symlink_into_a_sibling_package() {
        let dir = std::env::temp_dir().join(format!("gsa-abi-symlink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("usr/lib")).unwrap();
        std::fs::write(
            dir.join("usr/lib/libelf-0.197.so"),
            crate::test_support::elf64(Some("libelf.so.1"), &[]),
        )
        .unwrap();
        std::os::unix::fs::symlink("libelf-0.197.so", dir.join("usr/lib/libelf.so.1")).unwrap();
        let view = InstalledView::with_root(
            dir.clone(),
            [
                pkg("elfutils", &[], &[], &["usr/lib/libelf-0.197.so"]),
                pkg("libelf", &[], &[], &["usr/lib/libelf.so.1"]),
            ],
        );

        // The new libelf-git archive ships only the symlink, no ELF of its own.
        assert!(
            soname_drift("libelf", &[], &view).is_empty(),
            "a symlink is not shipped bytes"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn zero_exposure_plans_clean() {
        // The refusal is conditional: a drift with nothing stranded (the
        // consumer owns no probeable ELF, no declared pinner) plans clean —
        // the abi-soname row is a refusal row and never rides a clean plan.
        let view = InstalledView::new([pkg("consumer-app", &[], &[], &["usr/lib/libconsumer.so"])]);
        let drift = vec![Drift {
            pkgname: "abipkg".to_string(),
            name: "libfoo.so".to_string(),
            inst_ver: "1-64".to_string(),
            built_ver: Some("2-64".to_string()),
        }];
        let gate = abi_refusal_rows(
            "abipkg",
            "/a/abipkg.pkg.tar.zst",
            &drift,
            &view,
            &Coverage {
                tx_names: &["abipkg".to_string()],
                with_names: &[],
                later_installs: &[],
                recipe_of_name: &Default::default(),
                workspace: &Default::default(),
            },
        );
        assert!(gate.rows.is_empty(), "nothing stranded plans clean");
        assert!(gate.repairs.is_empty());
    }

    #[test]
    fn a_with_member_covers_and_names_itself() {
        // Issue #6: an out-of-tree consumer of the moved soname is covered
        // only as a member of the SAME transaction. `with_names` grants that
        // coverage and `with_members` reports the archive the caller must
        // add — the plan never pretends a refusal is gone when nothing will
        // install the consumer.
        let view = InstalledView::new([pkg(
            "stock-pin",
            &[],
            &["libfoo.so=1-64"],
            &["usr/lib/libstock.so"],
        )]);
        let drift = vec![Drift {
            pkgname: "abipkg".to_string(),
            name: "libfoo.so".to_string(),
            inst_ver: "1-64".to_string(),
            built_ver: Some("2-64".to_string()),
        }];
        let with = ["stock-pin".to_string()];
        let gate = abi_refusal_rows(
            "abipkg",
            "/a/abipkg.pkg.tar.zst",
            &drift,
            &view,
            &Coverage {
                tx_names: &["abipkg".to_string()],
                with_names: &with,
                later_installs: &[],
                recipe_of_name: &Default::default(),
                workspace: &Default::default(),
            },
        );
        assert!(gate.rows.is_empty(), "a transaction member is coverage");
        // The pinner class is covered by the upgrade only when its archive
        // is transacted: the caller's own pin check is what makes that real.
        assert_eq!(gate.with_members, vec!["stock-pin".to_string()]);
        // A with name that covers nothing is never added to the transaction.
        let unused = abi_refusal_rows(
            "abipkg",
            "/a/abipkg.pkg.tar.zst",
            &drift,
            &view,
            &Coverage {
                tx_names: &["abipkg".to_string()],
                with_names: &["bystander".to_string()],
                later_installs: &[],
                recipe_of_name: &Default::default(),
                workspace: &Default::default(),
            },
        );
        assert!(unused.with_members.is_empty());
        assert_eq!(unused.rows.len(), 2, "the refusal still stands");
    }

    #[test]
    fn rows_keep_the_frozen_shapes() {
        // An out-of-tree declared pinner strands the move: abi-soname per
        // drift plus abi-stock-pinner with the exact depstring.
        let view = InstalledView::new([pkg(
            "stock-pin",
            &[],
            &["libfoo.so=1-64"],
            &["usr/lib/libstock.so"],
        )]);
        let drift = vec![Drift {
            pkgname: "abipkg".to_string(),
            name: "libfoo.so".to_string(),
            inst_ver: "1-64".to_string(),
            built_ver: Some("2-64".to_string()),
        }];
        let gate = abi_refusal_rows(
            "abipkg",
            "/a/abipkg.pkg.tar.zst",
            &drift,
            &view,
            &Coverage {
                tx_names: &["abipkg".to_string()],
                with_names: &[],
                later_installs: &[],
                recipe_of_name: &Default::default(),
                workspace: &Default::default(),
            },
        );
        let rendered: Vec<String> = gate.rows.iter().map(|r| r.render()).collect();
        assert!(rendered.contains(
            &"abipkg refuse abi-soname /a/abipkg.pkg.tar.zst abipkg libfoo.so 1-64 2-64"
                .to_string()
        ));
        assert!(rendered.contains(
            &"abipkg refuse abi-stock-pinner /a/abipkg.pkg.tar.zst stock-pin libfoo.so=1-64"
                .to_string()
        ));
        assert_eq!(rendered.len(), 2);
        assert!(gate.repairs.is_empty());
        // The uncovered row shape is fixed.
        assert_eq!(
            abi_uncovered_row("p", "c").render(),
            "c refuse abi-consumer-uncovered p"
        );
    }

    #[test]
    fn coverage_plans_clean_and_schedules_repairs() {
        let dir = std::env::temp_dir().join(format!("gsa-abi-cover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("usr/lib")).unwrap();
        let elf = crate::test_support::elf64(Some("libconsumer.so.1"), &["libfoo.so.1"]);
        std::fs::write(dir.join("usr/lib/libconsumer.so.1"), &elf).unwrap();
        // The ELF-owning output of recipe `consumer-app` is a SPLIT output
        // (`consumer-app-libs`): link truth names pkgnames, the run order
        // (`later_installs`) names recipe ids. The identical name/id of the
        // old fixture masked the key mismatch entirely.
        let view = InstalledView::with_root(
            dir.clone(),
            [pkg(
                "consumer-app-libs",
                &[],
                &[],
                &["usr/lib/libconsumer.so.1"],
            )],
        );
        let drift = vec![Drift {
            pkgname: "abipkg".to_string(),
            name: "libfoo.so".to_string(),
            inst_ver: "1-64".to_string(),
            built_ver: Some("2-64".to_string()),
        }];
        // Uncovered linked consumer: the move refuses (abi-soname rides the
        // refusal plan alongside the abi-consumer row).
        let gate = abi_refusal_rows(
            "abipkg",
            "/a/abipkg.pkg.tar.zst",
            &drift,
            &view,
            &Coverage {
                tx_names: &["abipkg".to_string()],
                with_names: &[],
                later_installs: &[],
                recipe_of_name: &Default::default(),
                workspace: &Default::default(),
            },
        );
        let rendered: Vec<String> = gate.rows.iter().map(|r| r.render()).collect();
        assert_eq!(rendered.len(), 2, "abi-soname + abi-consumer: {rendered:?}");
        assert!(rendered.contains(
            &"abipkg refuse abi-consumer /a/abipkg.pkg.tar.zst consumer-app-libs".to_string()
        ));
        assert!(gate.repairs.is_empty());
        // Rule 25(d) / F1 ("coverage = same transaction OR later in-run
        // install for consumers"): the run rebuilds recipe `consumer-app`
        // later — the move lands clean and the repair target rides the plan
        // under the RECIPE-ID key the marker surface reads back.
        let recipe_of_name = std::collections::BTreeMap::from([(
            "consumer-app-libs".to_string(),
            "consumer-app".to_string(),
        )]);
        let gate = abi_refusal_rows(
            "abipkg",
            "/a/abipkg.pkg.tar.zst",
            &drift,
            &view,
            &Coverage {
                tx_names: &["abipkg".to_string()],
                with_names: &[],
                later_installs: &["consumer-app".to_string()],
                recipe_of_name: &recipe_of_name,
                workspace: &["consumer-app-libs".to_string()].into(),
            },
        );
        assert!(gate.rows.is_empty(), "covered plans clean");
        assert_eq!(gate.repairs, vec!["consumer-app".to_string()]);
        // The excluded output is named like its base. Repairing the linked
        // sibling must not suppress this output's separate stock pin.
        let view = InstalledView::with_root(
            dir.clone(),
            [
                pkg("consumer-app-libs", &[], &[], &["usr/lib/libconsumer.so.1"]),
                pkg("consumer-app", &[], &["libfoo.so=1-64"], &[]),
            ],
        );
        let gate = abi_refusal_rows(
            "abipkg",
            "/a/abipkg.pkg.tar.zst",
            &drift,
            &view,
            &Coverage {
                tx_names: &["abipkg".to_string()],
                with_names: &[],
                later_installs: &["consumer-app".to_string()],
                recipe_of_name: &recipe_of_name,
                workspace: &["consumer-app-libs".to_string()].into(),
            },
        );
        assert!(gate
            .rows
            .iter()
            .any(|row| row.render().contains("abi-stock-pinner")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    /// The icu-git wall's third false positive (2026-10-30): an out-of-tree
    /// pin on ANOTHER generation/class (`libicuuc.so=78-32`) must not row
    /// against the `libicuuc.so=79-64 → 80-64` move — while a pin on the
    /// vanishing generation itself still rows.
    fn stock_pinners_scope_to_the_moving_entry() {
        let view = InstalledView::new([
            pkg(
                "lib32-libxml2",
                &[],
                &["libicuuc.so=78-32"],
                &["usr/lib32/libxml2.so.16"],
            ),
            pkg(
                "stock-pin",
                &[],
                &["libicuuc.so=79-64"],
                &["usr/lib/libpin.so"],
            ),
        ]);
        let drift = vec![Drift {
            pkgname: "icu-git".to_string(),
            name: "libicuuc.so".to_string(),
            inst_ver: "79-64".to_string(),
            built_ver: Some("80-64".to_string()),
        }];
        let pinners = stock_pinners(&view, &drift);
        assert_eq!(
            pinners,
            vec![("stock-pin".to_string(), "libicuuc.so=79-64".to_string())],
            "a 78-32 pin is a different class+generation and must not count: {pinners:?}"
        );
    }

    #[test]
    fn workspace_pinners_stay_with_the_consumer_class() {
        // A workspace recipe output never rows as abi-stock-pinner (fish's
        // split rule) — and a workspace pinner with no link truth is not a
        // strand at all (its pin is pacman's transaction-time backstop).
        let view = InstalledView::new([pkg(
            "app-git",
            &[],
            &["libfoo.so=1-64"],
            &["usr/lib/libapp.so"],
        )]);
        let drift = vec![Drift {
            pkgname: "abipkg".to_string(),
            name: "libfoo.so".to_string(),
            inst_ver: "1-64".to_string(),
            built_ver: Some("2-64".to_string()),
        }];
        let mut workspace = std::collections::BTreeSet::new();
        workspace.insert("app-git".to_string());
        let gate = abi_refusal_rows(
            "abipkg",
            "/a/abipkg.pkg.tar.zst",
            &drift,
            &view,
            &Coverage {
                tx_names: &["abipkg".to_string()],
                with_names: &[],
                later_installs: &[],
                recipe_of_name: &Default::default(),
                workspace: &workspace,
            },
        );
        let rendered: Vec<String> = gate.rows.iter().map(|r| r.render()).collect();
        assert!(
            !rendered.iter().any(|r| r.contains("abi-stock-pinner")),
            "workspace outputs are never stock-pinner rows: {rendered:?}"
        );
        assert!(gate.rows.is_empty(), "nothing stranded plans clean");
    }

    #[test]
    fn link_truth_probes_files_and_names_the_consumer() {
        let dir = std::env::temp_dir().join(format!("gsa-abi-rows-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("usr/lib")).unwrap();
        let elf = crate::test_support::elf64(Some("libconsumer.so.1"), &["libfoo.so.1"]);
        std::fs::write(dir.join("usr/lib/libconsumer.so.1"), &elf).unwrap();
        let view = InstalledView::with_root(
            dir.clone(),
            [pkg("consumer-app", &[], &[], &["usr/lib/libconsumer.so.1"])],
        );
        let moved = Drift {
            pkgname: "abipkg".to_string(),
            name: "libfoo.so".to_string(),
            inst_ver: "1-64".to_string(),
            built_ver: Some("2-64".to_string()),
        };
        assert_eq!(
            linked_consumers(&view, std::slice::from_ref(&moved)),
            vec!["consumer-app".to_string()]
        );
        let other = Drift {
            pkgname: "abipkg".to_string(),
            name: "libother.so".to_string(),
            inst_ver: "1-64".to_string(),
            built_ver: Some("2-64".to_string()),
        };
        assert!(linked_consumers(&view, &[other]).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn link_truth_is_scoped_to_the_moved_generation_and_class() {
        // 2026-10-30 icu-git wall: a `libicuuc.so=79-64 → 80-64` move must
        // flag the .79 linker and NEVER the .78 linkers (stranded by an
        // EARLIER move — not this one) nor a 32-bit need (class truth).
        let dir = std::env::temp_dir().join(format!("gsa-abi-scope-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("usr/lib")).unwrap();
        std::fs::create_dir_all(dir.join("usr/lib32")).unwrap();
        let write = |rel: &str, needed: &str| {
            let elf = crate::test_support::elf64(Some("libconsumer.so.1"), &[needed]);
            std::fs::write(dir.join(rel), &elf).unwrap();
        };
        write("usr/lib/libc79.so", "libicuuc.so.79");
        write("usr/lib/libc78.so", "libicuuc.so.78");
        write("usr/lib32/libc79-32.so", "libicuuc.so.79");
        let view = InstalledView::with_root(
            dir.clone(),
            [
                pkg("consumer79", &[], &[], &["usr/lib/libc79.so"]),
                pkg("consumer78", &[], &[], &["usr/lib/libc78.so"]),
                pkg("consumer79-32", &[], &[], &["usr/lib32/libc79-32.so"]),
            ],
        );
        let moved = Drift {
            pkgname: "icu-git".to_string(),
            name: "libicuuc.so".to_string(),
            inst_ver: "79-64".to_string(),
            built_ver: Some("80-64".to_string()),
        };
        assert_eq!(
            linked_consumers(&view, std::slice::from_ref(&moved)),
            vec!["consumer79".to_string()],
            "only the moved generation AND class is a linked consumer"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
