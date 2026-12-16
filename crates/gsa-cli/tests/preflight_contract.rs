//! Integration tests for CLI preflight, privilege gating, and store sync ordering
//! (`F-CLI-04`, `F-CLI-05`, `F-CLI-06`): usage errors must fire BEFORE privilege
//! gates and BEFORE mutating the recipe store.

use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gsa-cli-preflight-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn setup_workspace(root: &Path) {
    std::fs::create_dir_all(root.join("config")).unwrap();
    std::fs::create_dir_all(root.join("packages/p1")).unwrap();
    std::fs::write(
        root.join("config/build-defaults.conf"),
        "lanes=1\njobs=1\nintensity=low\nmemory_per_job_gib=3\ncore_memory_per_job_gib=4\nreserved_memory_gib=2\n",
    )
    .unwrap();
    std::fs::write(root.join("config/recipe-store.toml"), "version = 1\n").unwrap();
    std::fs::write(
        root.join("packages/p1/gsa.toml"),
        "id = \"p1\"\ngroups = [\"git\"]\n",
    )
    .unwrap();
    std::fs::write(root.join("packages/p1/.SRCINFO"), "pkgbase = p1\npkgver = 1.0.0\npkgrel = 1\narch = any\nsource = https://example.invalid/p1-1.0.0.tar.gz\npkgname = p1\n").unwrap();
    std::fs::write(root.join("config/abi-exclusions.conf"), "# empty\n").unwrap();
    std::fs::write(
        root.join("packages/p1/PKGBUILD"),
        "pkgname=p1\npkgver=1.0.0\npkgrel=1\narch=(any)\nsource=(https://example.invalid/p1-1.0.0.tar.gz)\n",
    )
    .unwrap();
}

fn run_gsa(ws: &Path, state: &Path, build: &Path, args: &[&str]) -> (i32, String, String) {
    // `GSA_CONF_DIR` replaces the whole config ladder, so the host's
    // `/etc/gsa` and `~/.config/gsa` cannot answer `project = …` over the
    // fixture's own roots (rule 57; round-2 audit F-R2-C-03).
    let conf = state
        .parent()
        .map(|parent| parent.join("conf"))
        .unwrap_or_else(|| state.to_path_buf());
    std::fs::create_dir_all(&conf).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_gsa"))
        .args(args)
        .current_dir(if ws.exists() { ws } else { &conf })
        .env_remove("GSA_RECIPES_DIR")
        .env("HOME", &conf)
        .env("GSA_STATE_DIR", state)
        .env("GSA_BUILD_DIR", build)
        .env("GSA_CONF_DIR", &conf)
        .env("GIT_CONFIG_COUNT", "0")
        .output()
        .expect("spawn gsa");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn f_r2_c_01_usage_answers_before_a_missing_workspace_and_dry_run_never_fetches() {
    // Round-2 audit F-R2-C-01: the workspace probe ran with `fetch: true`
    // BEFORE the usage preflights, so a host with no store answered `NeedsRoot`
    // (rc 3) to `--lanes 0` and a `--dry-run` could clone the store.
    if gsa_model::privilege::effective_uid() == 0 {
        return;
    }
    let dir = scratch("r2c01");
    let ws = dir.join("absent-recipes");
    let state = dir.join("state");
    let build = dir.join("build");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&build).unwrap();

    for args in [
        &["-B", "--lanes", "0", "p1"][..],
        &["-Su", "--lanes", "0"][..],
    ] {
        let (rc, _out, err) = run_gsa(&ws, &state, &build, args);
        assert_eq!(
            rc, 2,
            "{args:?} is a usage error on a host with no workspace, got {rc}: {err}"
        );
    }

    // An explicit empty flat workspace keeps this dry run offline.
    std::fs::create_dir_all(dir.join("conf/config")).unwrap();
    std::fs::write(dir.join("conf/config/recipe-store.toml"), "version = 1\n").unwrap();
    std::fs::write(dir.join("conf/config/build-defaults.conf"), "").unwrap();
    let db = dir.join("pacman-db");
    std::fs::create_dir_all(db.join("local")).unwrap();
    let pacman_conf = dir.join("pacman.conf");
    std::fs::write(
        &pacman_conf,
        format!("[options]\nDBPath = {}\n", db.display()),
    )
    .unwrap();
    let (rc, out, err) = run_gsa(
        &ws,
        &state,
        &build,
        &[
            "-Su",
            "--dry-run",
            "--lanes",
            "1",
            "--config",
            pacman_conf.to_str().unwrap(),
        ],
    );
    assert_eq!(
        rc, 0,
        "an empty ownership inventory needs no rebuild: {err}"
    );
    assert!(
        out.contains("No GSA-owned recipes need rebuilding."),
        "{out}"
    );
    assert!(
        !ws.exists(),
        "a dry run must never clone the recipe store: {}",
        ws.display()
    );
    assert_eq!(
        std::fs::read_dir(&state).unwrap().count(),
        0,
        "a dry run must not create state under {}",
        state.display()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn f_cli_04_usage_preflight_runs_before_privilege_gate() {
    if gsa_model::privilege::effective_uid() == 0 {
        return;
    }
    let dir = scratch("cli04");
    let ws = dir.join("recipes");
    let state = dir.join("state");
    let build = dir.join("build");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&build).unwrap();
    setup_workspace(&ws);

    for args in [
        &["-B", "--lanes", "0", "p1"][..],
        &["-B", "--prefetch-ahead", "bogus", "p1"][..],
        &["-B", "--vcs-skip-tolerance", "bogus", "p1"][..],
        &["-Su", "--vcs-skip-tolerance", "bogus"][..],
    ] {
        let (rc, _out, err) = run_gsa(&ws, &state, &build, args);
        assert_eq!(
            rc, 2,
            "{args:?} must fail with usage rc 2 before privilege gate, got {rc}: {err}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn f_cli_05_sy_rejects_selectors_and_gates_without_a_workspace() {
    if gsa_model::privilege::effective_uid() == 0 {
        return;
    }
    let dir = scratch("cli05");
    let ws = dir.join("missing-recipes");
    let state = dir.join("state");
    let build = dir.join("build");
    let (rc, _out, err) = run_gsa(&ws, &state, &build, &["-Sy", "p1"]);
    assert_eq!(rc, 2, "-Sy accepts no recipe selection: {err}");
    assert!(err.contains("takes no selection"), "{err}");

    let (rc, _out, err) = run_gsa(&ws, &state, &build, &["-Sy"]);
    assert_eq!(rc, 3, "the pacman refresh requires root: {err}");
    assert!(err.contains("unless you are root"), "{err}");
    assert!(!ws.exists(), "the refresh must not populate a recipe store");
    assert!(!state.exists(), "the refresh must not create GSA state");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn f_cli_06_maint_validates_syntax_and_selection_before_privilege_gate() {
    if gsa_model::privilege::effective_uid() == 0 {
        return;
    }
    let dir = scratch("cli06");
    let ws = dir.join("recipes");
    let state = dir.join("state");
    let build = dir.join("build");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&build).unwrap();
    setup_workspace(&ws);

    for args in [
        &["-Ml", "--keep", "abc"][..],
        &["-Mh", "--show", "0"][..],
        &["-Ms", "--add", "bad/name", "p1"][..],
        &["-Ms", "--add", "@stale", "p1"][..],
        &["-Mw", "--add"][..],
        &["-Mc", "nonexistent-pkg"][..],
        &["-Ms", "--add", "myset", "nonexistent-pkg"][..],
        &["-Mw", "--remove", "nonexistent-pkg"][..],
    ] {
        let (rc, _out, err) = run_gsa(&ws, &state, &build, args);
        assert_eq!(
            rc, 2,
            "{args:?} must fail with usage rc 2 before privilege gate, got {rc}: {err}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
