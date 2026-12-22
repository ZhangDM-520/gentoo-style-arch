//! The `--qa-check` seam wiring and the install-run QA report surface
//! (contract §D.1, §E.4): the engine-side assembly for the `gsa-qa` check
//! registry — workspace + installed-DB input — and the prose-summary block
//! of `report`-severity findings. The registry itself, its checks and their
//! severity enforcement live in `gsa-qa`; this module only gathers input and
//! renders nothing itself.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::exit::{self, Exit};
use gsa_qa::input::{collect_archives_checked, QaArchive, QaInput, Workspace};
use gsa_qa::QaInstalled;

/// The installed-DB view the installed-DB-scope checks read: `gsa-install`'s
/// `LocalDb` (a fixture's fabricated `local/` tree answers through the
/// `pacman-conf DBPath` stub, never the host's). Unreadable/absent = an
/// empty view — those checks then report `skipped`, never a fake clean.
fn installed_view_for(conf: Option<&std::path::Path>) -> Vec<QaInstalled> {
    let Ok(db_root) = gsa_install::localdb::pacman_db_root_for(conf) else {
        return Vec::new();
    };
    let Ok(db) = gsa_install::LocalDb::load(&db_root) else {
        return Vec::new();
    };
    db.packages()
        .into_iter()
        .map(|pkg| QaInstalled {
            name: pkg.name.clone(),
            version: pkg.version.clone(),
            provides: pkg.provides.clone(),
            depends: pkg.depends.clone(),
            files: pkg.files.clone(),
        })
        .collect()
}

/// The hidden `--qa-check <name> [ref…]` seam (contract §D.1): run exactly
/// one named check and print its findings. rc per §G — 0 ran (report
/// findings never change rc), 2 usage/unknown name, 3 an install-refusing
/// check found ≥1 finding (gsa_qa::seam holds the classes).
pub fn run_qa_check(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    exit::render(run_qa_check_inner(args, out, err), err)
}

fn run_qa_check_inner(
    args: &[String],
    out: &mut dyn Write,
    _err: &mut dyn Write,
) -> Result<i32, Exit> {
    // Strip the accepted state modifier before passing positional arguments.
    let mut positional: Vec<String> = Vec::with_capacity(args.len());
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--state-dir" {
            iter.next();
            continue;
        }
        positional.push(arg.clone());
    }
    let args: &[String] = &positional;
    let root = crate::resolve_root().map_err(crate::RootFailure::message);
    Ok(gsa_qa::seam::run_qa_check(
        args,
        root.as_deref().map_err(String::as_str),
        &installed_view_for(None),
        out,
        _err,
    ))
}

/// Explicit archives can live outside every cache. Preserve the exact
/// paths and resolved recipe identities that formed the transaction.
pub fn report_transaction(
    archives: &[(String, PathBuf)],
    plan: &[gsa_model::PlanRow],
    workspace: Result<Workspace, String>,
    conf: Option<&Path>,
    settled: Option<&gsa_abi::InstalledView>,
) -> Vec<String> {
    let mut targets = Vec::new();
    // A refusal or skip can still report recipe lints. It has no
    // transaction payload, so never substitute an archive from the cache.
    if archives.is_empty() {
        for row in plan {
            let id = row.pkg.as_str().to_owned();
            if !targets.contains(&id) {
                targets.push(id);
            }
        }
        if targets.is_empty() {
            return Vec::new();
        }
    }
    let mut lines = Vec::new();
    let mut selected = Vec::new();
    for (id, path) in archives {
        if !targets.contains(id) {
            targets.push(id.clone());
        }
        match gsa_recipe::pkginfo::read_pkginfo(path) {
            Ok(pkginfo) => selected.push(QaArchive {
                recipe_id: id.clone(),
                path: path.clone(),
                pkginfo: Some(pkginfo),
            }),
            Err(error) => lines.push(format!(
                "QA incomplete: cannot read {} for {id}: {error}",
                path.display()
            )),
        }
    }
    lines.extend(report(&targets, workspace, conf, Some(selected), settled));
    lines
}

pub fn report_workspace(
    targets: &[String],
    workspace: Result<Workspace, String>,
    conf: Option<&Path>,
) -> Vec<String> {
    report(targets, workspace, conf, None, None)
}

fn report(
    targets: &[String],
    workspace: Result<Workspace, String>,
    conf: Option<&Path>,
    selected: Option<Vec<QaArchive>>,
    settled: Option<&gsa_abi::InstalledView>,
) -> Vec<String> {
    let workspace = match workspace {
        Ok(workspace) => workspace,
        Err(error) => return vec![format!("QA incomplete: {error}")],
    };
    let mut lines = Vec::new();
    for id in targets {
        if !workspace.recipes.iter().any(|recipe| recipe.id == *id) {
            lines.push(format!("QA incomplete: no recipe metadata for {id}"));
        }
    }
    let mut warnings = Vec::new();
    let archives = selected.unwrap_or_else(|| {
        collect_archives_checked(&workspace.recipes, targets, &mut warnings).unwrap_or_else(
            |error| {
                lines.push(format!("QA incomplete: {error}"));
                Vec::new()
            },
        )
    });
    lines.extend(
        String::from_utf8_lossy(&warnings)
            .lines()
            .map(str::to_owned),
    );
    let installed = match settled {
        Some(view) => view
            .packages()
            .map(|pkg| QaInstalled {
                name: pkg.name.clone(),
                version: pkg.version.clone(),
                provides: pkg.provides.clone(),
                depends: pkg.depends.clone(),
                files: pkg.files.clone(),
            })
            .collect(),
        None => installed_view_for(conf),
    };
    let input = QaInput {
        recipes: &workspace.recipes,
        targets,
        archives: &archives,
        installed: &installed,
        exclusions: &workspace.exclusions,
    };
    let findings = gsa_qa::report::report_findings(&input);
    lines.extend(gsa_qa::report::render_lines(&findings));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn transaction_qa_names_the_selected_archive_even_outside_the_cache() {
        let root = std::env::temp_dir().join(format!("gsa-qa-explicit-{}", std::process::id()));
        let path = root.join("external-1.pkg.tar.zst");
        let workspace = Workspace {
            recipes: Vec::new(),
            exclusions: Vec::new(),
            unlintable: Vec::new(),
        };
        let lines = report_transaction(
            &[("external".into(), path.clone())],
            &[],
            Ok(workspace),
            Some(&root.join("missing.conf")),
            None,
        );
        assert!(
            lines
                .iter()
                .any(|line| line.contains(&path.display().to_string())),
            "{lines:?}"
        );
        assert!(lines
            .iter()
            .any(|line| line.contains("no recipe metadata for external")));
    }

    #[test]
    fn missing_qa_context_reports_incomplete_coverage() {
        let lines = report_workspace(&["demo".into()], Err("missing metadata".into()), None);
        assert!(lines.iter().any(|line| line.contains("incomplete")));
    }

    #[test]
    fn installed_view_respects_explicit_pacman_config_dbpath() {
        let dir = std::env::temp_dir().join(format!(
            "gsa-cli-qa-conf-{}-{}",
            std::process::id(),
            std::thread::current()
                .name()
                .unwrap_or("t")
                .replace(':', "_")
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db = dir.join("target-db");
        let desc_dir = db.join("local/demo-pkg-1.0-1");
        std::fs::create_dir_all(&desc_dir).unwrap();
        std::fs::write(
            desc_dir.join("desc"),
            "%NAME%\ndemo-pkg\n\n%VERSION%\n1.0-1\n\n",
        )
        .unwrap();
        std::fs::write(desc_dir.join("files"), "%FILES%\nusr/bin/demo\n\n").unwrap();
        let conf: PathBuf = dir.join("pacman.conf");
        std::fs::write(&conf, format!("[options]\nDBPath = {}\n", db.display())).unwrap();

        let pkgs = installed_view_for(Some(&conf));
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].name, "demo-pkg");
        assert_eq!(pkgs[0].version, "0:1.0-1");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
