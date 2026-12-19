//! Deadline-bound capture for noninteractive probes.
use rustix::{
    fs::{fcntl_setfl, OFlags},
    process::{kill_process_group, Pid, Signal},
};
use std::{
    io::{self, Read},
    os::unix::process::CommandExt,
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};
#[derive(Debug)]
pub enum BoundedError {
    Timeout,
    Io(io::Error),
}

/// Read one chunk per pipe per turn so a busy writer cannot starve the
/// other pipe or prevent deadline checks. Discard excess diagnostics.
fn drain(pipe: &mut impl Read, bytes: &mut Vec<u8>, cap: usize) -> io::Result<Option<usize>> {
    let mut buf = [0; 16384];
    match pipe.read(&mut buf) {
        Ok(n) => {
            bytes.extend_from_slice(&buf[..n.min(cap - bytes.len())]);
            Ok(Some(n))
        }
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Capture stdout and the first 4 KiB of stderr, with stdin closed.
/// On expiry, kill the private probe group and reap the direct child.
pub fn output(cmd: &mut Command, limit: Duration) -> Result<Output, BoundedError> {
    let start = Instant::now();
    let mut child = cmd
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(BoundedError::Io)?;
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let result = (|| -> io::Result<Option<Output>> {
        fcntl_setfl(&out, OFlags::NONBLOCK)?;
        fcntl_setfl(&err, OFlags::NONBLOCK)?;
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        while start.elapsed() < limit {
            const STDOUT_LIMIT: usize = 8 * 1024 * 1024;
            let a = drain(&mut out, &mut stdout, STDOUT_LIMIT + 1)?;
            if stdout.len() > STDOUT_LIMIT {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "subprocess stdout exceeded 8 MiB",
                ));
            }
            let b = drain(&mut err, &mut stderr, 4096)?;
            // Keep the group leader's PID reserved until both pipes reach EOF.
            if (a, b) == (Some(0), Some(0)) {
                if let Some(status) = child.try_wait()? {
                    return Ok(Some(Output {
                        stdout,
                        stderr,
                        status,
                    }));
                }
            }
            if a.unwrap_or(0) + b.unwrap_or(0) == 0 {
                std::thread::sleep(
                    Duration::from_millis(2).min(limit.saturating_sub(start.elapsed())),
                );
            }
        }
        Ok(None)
    })();
    if let Ok(Some(output)) = result {
        return Ok(output);
    }
    let _ = kill_process_group(Pid::from_child(&child), Signal::KILL);
    let _ = child.kill();
    child.wait().map_err(BoundedError::Io)?;
    Err(result.err().map_or(BoundedError::Timeout, BoundedError::Io))
}

#[test]
fn deadline_reaps_child() {
    let dir = std::env::temp_dir().join(format!("gsa-deadline-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let started = Instant::now();
    let result = output(
        Command::new("sh").current_dir(&dir).args([
            "-c",
            "echo $$ > pid; (echo running; exec sleep 5) & echo $! >> pid; wait",
        ]),
        Duration::from_millis(250),
    );
    let pids = std::fs::read_to_string(dir.join("pid")).unwrap();
    std::fs::remove_file(dir.join("pid")).unwrap();
    std::fs::remove_dir(dir).unwrap();
    assert!(matches!(result, Err(BoundedError::Timeout)));
    assert!(started.elapsed() < Duration::from_secs(3));
    let mut pids = pids.lines();
    assert!(!std::path::Path::new(&format!("/proc/{}", pids.next().unwrap())).exists());
    // An orphan may briefly be a zombie, but must no longer hold stdout.
    let pipe = format!("/proc/{}/fd/1", pids.next().unwrap());
    while std::fs::read_link(&pipe).is_ok() {
        assert!(started.elapsed() < Duration::from_secs(3));
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn drains_excess_stderr() {
    let result = output(
        Command::new("sh").args(["-c", "head -c 262144 /dev/zero >&2; echo done"]),
        Duration::from_secs(3),
    )
    .unwrap();
    assert_eq!(result.stdout, b"done\n");
    assert_eq!(result.stderr, vec![0; 4096]);
}

#[test]
fn oversized_stdout_refuses_the_probe() {
    let result = output(
        Command::new("head").args(["-c", "9000000", "/dev/zero"]),
        Duration::from_secs(5),
    );
    assert!(
        matches!(result, Err(BoundedError::Io(error)) if error.kind() == io::ErrorKind::InvalidData)
    );
}
