// Re-run a libtest case with its fixture environment set before the process
// starts. The parent reports any child failure through the normal harness.
fn run_with_env(configure: impl FnOnce(&mut std::process::Command)) -> bool {
    let thread = std::thread::current();
    let name = thread.name().expect("libtest names its test threads");
    const CASE: &str = "_GSA_ISOLATED_TEST_CASE";
    if std::env::var(CASE).as_deref() == Ok(name) {
        return false;
    }
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", name, "--nocapture"])
        .env(CASE, name);
    configure(&mut command);
    let output = command.output().expect("execute isolated test");
    assert!(
        output.status.success()
            && String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"),
        "isolated {name}: {}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    true
}

// Use the parent's scratch path when setup starts before the environment is
// configured. A child only sees paths passed to its own invocation.
#[allow(dead_code)]
fn isolated_root(create: impl FnOnce() -> std::path::PathBuf) -> std::path::PathBuf {
    std::env::var_os("_GSA_ISOLATED_TEST_ROOT").map_or_else(create, Into::into)
}
