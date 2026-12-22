//! `--abi-need-check` hidden seam: native Rust entry point for
//! `tools/abi-need-check.sh` and the pacman PreTransaction hook.

use std::env;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use gsa_abi::need_check::{file_install_txn, run_need_check, NeedCheckConfig};
use gsa_model::abi_exclusions::AbiExclusions;
use gsa_model::config::{conf_layers_with, parse_layer, GsaConfig, GSA_CONF_NAME};

const USAGE: &str = "\
Usage: abi-need-check [--quiet] [<archive-or-pkgdir>...]
       abi-need-check [--quiet] --from-names

Exit status: 0 clean or warnings only, 1 fatal findings, 2 usage or environment error.
--quiet suppresses the clean lines; findings are always printed.
";

fn env_nonempty(name: &str) -> Option<String> {
    env::var(name).ok().filter(|s| !s.is_empty())
}

fn build_user_home() -> Option<PathBuf> {
    env_nonempty("SUDO_HOME")
        .map(PathBuf::from)
        .or_else(|| gsa_model::config::build_user_home().ok())
}

/// Resolve the configured `project` directory via `gsa-model`'s config layer
/// resolution (user layer overrides `/etc/gsa/gsa.conf`). `SUDO_HOME` overrides
/// the build-user home when set.
fn resolve_project_from_config(home: &Path) -> Option<PathBuf> {
    if let Some(conf) = env_nonempty("GSA_CONF") {
        let text = std::fs::read_to_string(&conf).ok()?;
        let cfg = parse_layer(&text, &conf, home).ok()?;
        return cfg.project;
    }
    let env_dir = env_nonempty("GSA_CONF_DIR");
    let layers = conf_layers_with(env_dir.as_deref(), home);
    let mut cfg = GsaConfig::default();
    for dir in &layers.dirs {
        let path = dir.join(GSA_CONF_NAME);
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Ok(layer) = parse_layer(&text, &path.to_string_lossy(), home) {
            cfg = cfg.merged_with(layer);
        }
    }
    cfg.project
}

/// Resolve `abi-exclusions.conf` in the exact order documented by
/// `tools/abi-need-check.sh`.
fn resolve_exclusions() -> Result<AbiExclusions, String> {
    if let Some(explicit) = env_nonempty("GSA_ABI_NEED_CHECK_EXCLUSIONS") {
        return Ok(AbiExclusions::load_optional(Path::new(&explicit))?.unwrap_or_default());
    }
    let state_dir = env_nonempty("GSA_STATE_DIR").unwrap_or_else(|| "/var/lib/gsa".to_string());
    let state_excl = Path::new(&state_dir).join("abi/exclusions.conf");
    if let Some(registry) = AbiExclusions::load_optional(&state_excl)? {
        return Ok(registry);
    }
    let Some(home) = build_user_home() else {
        return Ok(AbiExclusions::default());
    };
    if let Some(project) = resolve_project_from_config(&home) {
        let candidate = project.join("config/abi-exclusions.conf");
        if let Some(registry) = AbiExclusions::load_optional(&candidate)? {
            return Ok(registry);
        }
    }
    let store_excl = home.join(".local/share/gsa/recipes/config/abi-exclusions.conf");
    Ok(AbiExclusions::load_optional(&store_excl)?.unwrap_or_default())
}

pub fn run_abi_need_check(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let mut quiet = false;
    let mut from_names = false;
    let mut targets: Vec<String> = Vec::new();

    for arg in args {
        match arg.as_str() {
            "--quiet" => quiet = true,
            "--from-names" => from_names = true,
            "-h" | "--help" => {
                let _ = write!(out, "{USAGE}");
                return 2;
            }
            s if s.starts_with('-') => {
                let _ = writeln!(err, "abi-need-check: unknown argument: {s}");
                let _ = write!(out, "{USAGE}");
                return 2;
            }
            _ => targets.push(arg.clone()),
        }
    }

    if from_names && !targets.is_empty() {
        let _ = writeln!(
            err,
            "abi-need-check: --from-names takes names on stdin, not arguments"
        );
        let _ = write!(out, "{USAGE}");
        return 2;
    }
    if !from_names && targets.is_empty() {
        let _ = writeln!(
            err,
            "abi-need-check: no inputs — pass archives, package roots, or --from-names"
        );
        let _ = write!(out, "{USAGE}");
        return 2;
    }

    let inputs = if from_names {
        let stdin = io::stdin();
        let mut names = Vec::new();
        for line_res in stdin.lock().lines() {
            match line_res {
                Ok(line) => {
                    if !line.is_empty() {
                        names.push(line);
                    }
                }
                Err(e) => {
                    let _ = writeln!(err, "abi-need-check: failed reading stdin: {e}");
                    return 2;
                }
            }
        }
        names
    } else {
        targets
    };

    let state_dir = env_nonempty("GSA_STATE_DIR").unwrap_or_else(|| "/var/lib/gsa".to_string());
    let cache_dir = env_nonempty("GSA_ABI_NEED_CHECK_CACHE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/cache/pacman/pkg"));
    let factcache_dir = env_nonempty("GSA_ABI_NEED_CHECK_FACTCACHE")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from("/var/cache/gsa-abi-need-check")));
    let binpkg_index = env_nonempty("GSA_ABI_NEED_CHECK_BINPKG")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(&state_dir).join("index/binpkg.jsonl"));
    let abi_root = env_nonempty("GSA_ABI_NEED_CHECK_ROOT")
        .map(PathBuf::from)
        .unwrap_or_default();
    let abi_localdb = env_nonempty("GSA_ABI_NEED_CHECK_LOCALDB")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/lib/pacman"));
    let file_install = from_names && file_install_txn();
    let exclusions = if file_install {
        AbiExclusions::default()
    } else {
        match resolve_exclusions() {
            Ok(registry) => registry,
            Err(reason) => {
                let _ = writeln!(err, "abi-need-check: invalid ABI exclusions: {reason}");
                AbiExclusions::default()
            }
        }
    };

    let cfg = NeedCheckConfig {
        quiet,
        from_names,
        exempt_absent: from_names,
        file_install,
        cache_dir,
        factcache_dir,
        abi_root,
        abi_localdb,
        exclusions,
        binpkg_index,
    };

    let report = run_need_check(&cfg, &inputs);
    for line in &report.lines {
        let _ = writeln!(out, "{line}");
    }
    for line in &report.stderr_lines {
        let _ = writeln!(err, "{line}");
    }
    report.exit_code
}
