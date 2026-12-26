//! The build-root precedence (contract §J.2): the run-scoped override is
//! above the environment on purpose — a lane child that re-resolves the
//! layout must land where its supervisor decided, not where a stale
//! `GSA_BUILD_DIR` pointed. One test, one process: the override lives behind
//! a `OnceLock`, so a second test in this file would observe the first's set.

use gsa_model::config::{
    build_root, build_root_override, build_root_with_source, set_build_root_override, GsaConfig,
};
use std::path::PathBuf;

include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/isolated-env.rs"
));

fn cfg(build_dir: Option<&str>) -> GsaConfig {
    GsaConfig {
        build_dir: build_dir.map(PathBuf::from),
        ..GsaConfig::default()
    }
}

#[test]
fn precedence_is_override_then_env_then_config() {
    for value in [None, Some("  "), Some("/env/tree")] {
        if run_with_env(|cmd| match value {
            Some(value) => {
                cmd.env("GSA_BUILD_DIR", value);
            }
            None => {
                cmd.env_remove("GSA_BUILD_DIR");
            }
        }) || std::env::var("GSA_BUILD_DIR").ok().as_deref() != value
        {
            continue;
        }
        assert_default_and_config(value);
    }
}

fn assert_default_and_config(value: Option<&str>) {
    let (root, source) = build_root_with_source(&cfg(Some("/conf/tree"))).unwrap();
    if value != Some("/env/tree") {
        assert_eq!(root, PathBuf::from("/conf/tree"));
        assert_eq!(source, "gsa.conf build_dir");
        let (root, source) = build_root_with_source(&cfg(None)).unwrap();
        assert_eq!(
            root,
            gsa_model::config::build_user_home()
                .unwrap()
                .join(".cache/gsa")
        );
        assert_eq!(source, "the built-in default");
        return;
    }
    assert_eq!(root, PathBuf::from("/env/tree"));
    assert_eq!(source, "GSA_BUILD_DIR");
    set_build_root_override(PathBuf::from("/chosen/tree"));
    assert_eq!(
        build_root(&cfg(Some("/conf/tree"))).unwrap(),
        PathBuf::from("/chosen/tree")
    );
    assert_eq!(
        build_root_override(),
        Some(std::path::Path::new("/chosen/tree"))
    );
    assert_eq!(
        build_root_with_source(&cfg(None)).unwrap().1,
        "this run's choice"
    );
}
