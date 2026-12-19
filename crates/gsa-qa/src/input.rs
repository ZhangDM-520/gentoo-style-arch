//! The checks' input surface: plain data assembled by the callers (the
//! `--qa-check` seam, the install gate, the report surface), so every check
//! is a pure function and the registry stays host-I/O-free.

use std::io::Write;
use std::path::{Path, PathBuf};

use gsa_recipe::pkginfo::{read_pkginfo, version_rank, Pkginfo, PkginfoError};
use gsa_recipe::{parse_srcinfo_rows, SrcinfoRows};

/// One workspace recipe as the QA checks see it: its id and directory plus
/// the section-tagged committed-`.SRCINFO` rows (fish `srcinfo_rows` — the
/// per-output `provides`/`conflicts` handles the swap and provides lints
/// need). Recipes without a committed `.SRCINFO` are NOT loaded (the lints'
/// input contract is the committed metadata, never a bash evaluation).
#[derive(Clone, Debug)]
pub struct QaRecipe {
    pub id: String,
    pub dir: PathBuf,
    pub rows: SrcinfoRows,
}

/// One built archive beside its recipe, with the `.PKGINFO` truth the
/// decision seam already read (rule 25(h): unreadable = `None`, never
/// probed).
#[derive(Clone, Debug)]
pub struct QaArchive {
    pub recipe_id: String,
    pub path: PathBuf,
    pub pkginfo: Option<Pkginfo>,
}

/// One installed package as the installed-DB-scope checks need it (name,
/// version, provides, depends — the `pacman -Qi`-equivalent view — plus the
/// owned-path list, the runtime file truth of rule 25(b)). The caller
/// converts its own DB reader (`gsa-install`'s `LocalDb`, or a fixture's
/// fabricated `local/` tree behind the `pacman-conf DBPath` stub) into this
/// shape; `gsa-qa` never shells to pacman.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QaInstalled {
    pub name: String,
    pub version: String,
    pub provides: Vec<String>,
    pub depends: Vec<String>,
    /// Owned paths from the local-DB `files` list (slash-less, as pacman
    /// records them). A soname maps to its owner by basename — the
    /// `pacman -Qo` equivalent for providers that carry no soname provide
    /// (`gsa-install::gates::needed_misses` consults the same truth; the
    /// vocabulary is mirrored here rather than imported because
    /// `gsa-install` depends on `gsa-qa`, not the other way round).
    pub files: Vec<String>,
}

/// What one check run inspects.
pub struct QaInput<'a> {
    /// The workspace recipes — the CONTEXT every workspace-wide set is
    /// computed over (all output names, every versioned constraint, the
    /// provider search).
    pub recipes: &'a [QaRecipe],
    /// Emit filter: a check reports only on recipes whose id is listed here;
    /// empty = the whole input. Context stays workspace-wide (above).
    pub targets: &'a [String],
    /// The archives under inspection (the run's archive sets; the install
    /// seam's candidates). Empty for recipe-scope runs.
    pub archives: &'a [QaArchive],
    /// The installed database view (empty = nothing installed is known).
    pub installed: &'a [QaInstalled],
    /// `config/abi-exclusions.conf` ids (rule 25(f)).
    pub exclusions: &'a [String],
}

impl QaInput<'_> {
    /// Should this recipe's findings be reported (the `targets` filter)?
    pub fn wanted(&self, recipe_id: &str) -> bool {
        self.targets.is_empty() || self.targets.iter().any(|t| t == recipe_id)
    }

    /// The loaded recipe with this id.
    pub fn recipe(&self, id: &str) -> Option<&QaRecipe> {
        self.recipes.iter().find(|r| r.id == id)
    }
}

/// A loaded workspace (recipes with committed `.SRCINFO` + the exclusions
/// registry).
pub struct Workspace {
    pub recipes: Vec<QaRecipe>,
    pub exclusions: Vec<String>,
    /// Recipes the lints could NOT read, with the reason (today: no
    /// committed `.SRCINFO`). The lints' input contract is the committed
    /// metadata, so such a recipe contributes no findings — listing it here
    /// is what lets `-Ma` say "not linted" instead of rendering the recipe
    /// clean (blind-review finding, 2026-11-11: exactly the recipe shape
    /// that hides a bad soname provide read as `recipe-contract clean`).
    pub unlintable: Vec<(String, String)>,
}

/// Load the QA view of a workspace: every topology recipe with a committed
/// `.SRCINFO` (parsed section-tagged) plus `config/abi-exclusions.conf`'s
/// ids. A malformed `.SRCINFO` or exclusions entry is an error naming the
/// file (the strict-loader contract, `docs/architecture.md`).
pub fn load_workspace(root: &Path) -> Result<Workspace, String> {
    let project = gsa_topo::load_project(root).map_err(|e| format!("config: {e}"))?;
    selected_workspace(&project, root, |_| Ok(None))
}

/// Use the selected topology, even when only this run's subjects were staged.
/// Supplied metadata provides context without fetching nonselected recipes.
pub fn selected_workspace(
    project: &gsa_topo::ProjectConfig,
    root: &Path,
    metadata: impl Fn(&gsa_model::TopologyRecord) -> Result<Option<String>, String>,
) -> Result<Workspace, String> {
    let mut recipes = Vec::new();
    let mut unlintable = Vec::new();
    for record in &project.topology.records {
        let dir = root.join(&record.path);
        let srcinfo = dir.join(".SRCINFO");
        let content = match metadata(record)? {
            Some(text) => Some(text),
            None => gsa_model::read::optional(&srcinfo).map_err(|e| {
                format!("cannot read committed metadata {}: {e}", srcinfo.display())
            })?,
        };
        let Some(content) = content else {
            unlintable.push((
                record.id.as_str().to_string(),
                format!(
                    "no committed .SRCINFO at {} — the recipe-contract lints read the committed metadata, so this recipe was not linted (regenerate it with makepkg --printsrcinfo)",
                    srcinfo.display()
                ),
            ));
            continue;
        };
        let rows =
            parse_srcinfo_rows(&content, &srcinfo.to_string_lossy()).map_err(|e| e.to_string())?;
        recipes.push(QaRecipe {
            id: record.id.as_str().to_string(),
            dir,
            rows,
        });
    }
    Ok(Workspace {
        recipes,
        unlintable,
        exclusions: project
            .abi_exclusions
            .iter()
            .map(|entry| entry.id.clone())
            .collect(),
    })
}

/// Collect the built archives to probe for the target recipes (or every
/// loaded recipe when `targets` is empty) across W4 shared `PKGDEST` and
/// each recipe directory: the newest archive per expected output name,
/// matched by `.PKGINFO`, and only for complete sets. Fails loud on layout
/// or directory-read errors and warns on damaged candidate archives.
pub fn collect_archives_checked(
    recipes: &[QaRecipe],
    targets: &[String],
    warn: &mut dyn std::io::Write,
) -> Result<Vec<QaArchive>, String> {
    let layout = gsa_model::config::build_layout_for_run()?;
    let mut out = Vec::new();
    for recipe in recipes {
        if !targets.is_empty() && !targets.iter().any(|t| t == &recipe.id) {
            continue;
        }
        let expected = recipe.rows.outputs();
        let mut by_name: Vec<(String, std::time::SystemTime, PathBuf, Pkginfo)> = Vec::new();
        let mut damaged: Vec<PathBuf> = Vec::new();
        for scan_dir in gsa_model::config::archive_dirs(&recipe.dir, &layout) {
            let entries = match std::fs::read_dir(&scan_dir) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(format!(
                        "cannot read archive dir {}: {error}",
                        scan_dir.display()
                    ));
                }
            };
            for entry in entries.flatten() {
                let path = entry.path();
                // Order matters (rule 71): a DIRECTORY is not an archive, but
                // a symlink loop, a dangling link or an unreadable file is not
                // ABSENT either — `is_file()` answers false for all of them,
                // so only `is_dir()` may skip, and `read_pkginfo` below gets
                // the last word on the rest (round-2 audit, F-R2-B-04).
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !name.ends_with(".pkg.tar.zst") || path.is_dir() {
                    continue;
                }
                let pkginfo = match read_pkginfo(&path) {
                    Ok(pkginfo) => pkginfo,
                    Err(error) => {
                        let ours = expected.is_empty()
                            || expected.iter().any(|want| {
                                name.strip_prefix(want.as_str())
                                    .is_some_and(|rest| rest.starts_with('-'))
                            });
                        if ours && matches!(error, PkginfoError::Io(_)) {
                            let _ = writeln!(
                                warn,
                                "gsa: warning: unreadable archive {}: {error}",
                                path.display()
                            );
                            damaged.push(path);
                        }
                        continue;
                    }
                };
                if !expected.is_empty() && !expected.contains(&pkginfo.pkgname) {
                    continue;
                }
                let mtime = std::fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                by_name.push((pkginfo.pkgname.clone(), mtime, path, pkginfo));
            }
        }
        // Version-ranked, the same order install discovery uses (the
        // wrong-skip fix): `vercmp` decides, version ties break to the
        // newest mtime, and pairs `vercmp` cannot rank keep the mtime order
        // — never string order. The mtime presort keeps ties deterministic.
        by_name.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.cmp(&b.2)));
        by_name.sort_by(|a, b| version_rank(&a.3.version, &b.3.version));
        for path in damaged {
            out.push(QaArchive {
                recipe_id: recipe.id.clone(),
                path,
                pkginfo: None,
            });
        }
        // Complete set only: every expected name must answer (a recipe with
        // no expectations at all takes whatever is readable).
        if !expected.is_empty() {
            let complete = expected
                .iter()
                .all(|want| by_name.iter().any(|(name, ..)| name == want));
            if !complete {
                continue;
            }
        }
        for want in &expected {
            let best = by_name.iter().find(|(name, ..)| name == want);
            if let Some((_, _, path, pkginfo)) = best {
                out.push(QaArchive {
                    recipe_id: recipe.id.clone(),
                    path: path.clone(),
                    pkginfo: Some(pkginfo.clone()),
                });
            }
        }
        if expected.is_empty() {
            by_name.sort_by(|a, b| a.0.cmp(&b.0));
            for (.., path, pkginfo) in by_name {
                out.push(QaArchive {
                    recipe_id: recipe.id.clone(),
                    path,
                    pkginfo: Some(pkginfo),
                });
            }
        }
    }
    Ok(out)
}

/// Convenience wrapper for callers without an error sink (legacy callers and
/// registry unit tests).
pub fn collect_archives(recipes: &[QaRecipe], targets: &[String]) -> Vec<QaArchive> {
    let mut stderr = std::io::stderr();
    match collect_archives_checked(recipes, targets, &mut stderr) {
        Ok(archives) => archives,
        Err(error) => {
            let _ = writeln!(stderr, "gsa: warning: {error}");
            Vec::new()
        }
    }
}

#[test]
fn catalog_context_does_not_need_a_checkout() {
    let root = std::env::temp_dir().join(format!("gsa-qa-stage-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(root.join("demo")).unwrap();
    std::fs::write(
        root.join("demo/.SRCINFO"),
        "pkgbase = demo\npkgname = staged\n",
    )
    .unwrap();
    let mut topology = gsa_topo::Topology::default();
    for id in ["demo", "provider"] {
        topology.records.push(gsa_model::TopologyRecord {
            id: gsa_model::RecipeId::new(id).unwrap(),
            path: id.into(),
            groups: vec![],
            edges: vec![],
            tags: vec![],
            source_line: 1,
        });
    }
    let project = gsa_topo::ProjectConfig {
        root: Default::default(),
        topology,
        defaults: gsa_topo::parse_build_defaults("lanes=auto\n", "defaults").unwrap(),
        abi_exclusions: vec![],
        sets: vec![],
    };
    let qa = selected_workspace(&project, &root, |row| {
        Ok((row.id.as_str() == "provider")
            .then(|| "pkgbase = provider\npkgname = libprovider\n".into()))
    })
    .unwrap();
    std::fs::remove_dir_all(root).unwrap();
    assert!(qa.unlintable.is_empty());
    assert_eq!(qa.recipes[0].rows.outputs(), ["staged"]);
    assert_eq!(qa.recipes[1].rows.outputs(), ["libprovider"]);
}
