//! Run history and log hygiene (contract §J.1/§B.7): run ids are 1-based
//! history positions, `show` re-renders the stored record unchanged, the
//! bounded retention keeps the newest unfinished run per selection, and log
//! retention keeps the newest N files per `<pkg>.log*` stem.

mod common;

use common::{append_run, run_record, Fixture};
use gsa_maint::{history, hygiene};
use gsa_state::RunHistory;

#[test]
fn run_ids_are_one_based_history_positions() {
    let fx = Fixture::new("history-ids");
    let state = fx.state();
    for pkg in ["alpha", "beta", "gamma"] {
        append_run(&state, &run_record(pkg, &[]));
    }

    let rows = history::list_rows(&state).unwrap();
    common::assert_row_grammar(&rows);
    let ids: Vec<&str> = rows.iter().map(|r| r.subject.as_str()).collect();
    assert_eq!(ids, vec!["1", "2", "3"]);
    assert!(
        rows[0].reason.contains("gsa -B alpha"),
        "{}",
        rows[0].reason
    );
    assert!(
        rows[2].reason.contains("gsa -B gamma"),
        "{}",
        rows[2].reason
    );

    let error = history::show(&state, 0).expect_err("run ids start at 1");
    assert!(error.contains("unknown run id 0"), "{error}");
    let error = history::show(&state, 4).expect_err("out of range");
    assert!(error.contains("unknown run id 4"), "{error}");
    assert!(
        error.contains("1-3"),
        "the recorded range is typeable, never Rust's 1..=3: {error}"
    );
}

#[test]
fn show_rerenders_the_stored_record_unchanged() {
    let fx = Fixture::new("history-show");
    let state = fx.state();
    let record = run_record("alpha", &["alpha", "beta"]);
    append_run(&state, &record);
    append_run(&state, &run_record("gamma", &[]));

    // What was stored is what is re-rendered: the same render_machine the
    // run emitted (contract §H.1).
    assert_eq!(history::show(&state, 1).unwrap(), record.render_machine());
    assert_eq!(
        history::show(&state, 2).unwrap(),
        run_record("gamma", &[]).render_machine()
    );
}

#[test]
fn history_retention_keeps_unfinished_runs() {
    let fx = Fixture::new("history-retention");
    let state = fx.state();
    // Record 1 is UNFINISHED (its continuation still owes `alpha`); the
    // 51 records after it are finished.
    append_run(&state, &run_record("alpha", &["alpha"]));
    for n in 2..=52 {
        append_run(&state, &run_record(&format!("done-{n}"), &[]));
    }
    let before = std::fs::read(state.runs_path()).unwrap();

    // Dry-run: the plan names every decision and compacts nothing.
    let plan = history::prune(&state, false).unwrap();
    common::assert_row_grammar(&plan);
    let kept = common::find_row(&plan, "1", "keep").expect("unfinished run kept");
    assert_eq!(kept.reason, "resume-pointer remaining-unfinished");
    assert!(common::find_row(&plan, "2", "prune").is_some());
    assert_eq!(
        std::fs::read(state.runs_path()).unwrap(),
        before,
        "a dry-run never compacts the store"
    );

    // Applied: RUN_HISTORY_KEEP newest finished records + every unfinished
    // record survive; only the oldest finished record (id 2) is dropped.
    let rows = history::prune(&state, true).unwrap();
    assert!(common::find_row(&rows, "2", "pruned").is_some());
    let (records, corrupt) = RunHistory::read(&state).unwrap();
    assert!(corrupt.is_empty());
    assert_eq!(records.len(), history::RUN_HISTORY_KEEP + 1);
    let commands: Vec<String> = records
        .iter()
        .map(|r| r.continuation.command.clone())
        .collect();
    assert!(
        commands[0].contains("gsa -B alpha"),
        "the unfinished record survives at the head"
    );
    assert!(
        commands.iter().any(|c| c == "gsa -B done-52"),
        "the newest finished record survives"
    );
    assert!(
        !commands.iter().any(|c| c == "gsa -B done-2"),
        "the oldest finished record is dropped"
    );
    // The ids renumber over the compacted history.
    let rows = history::list_rows(&state).unwrap();
    assert_eq!(rows.len(), history::RUN_HISTORY_KEEP + 1);
    assert_eq!(rows.last().unwrap().subject, "51");
}

#[test]
fn history_retention_keeps_one_resume_pointer_per_selection() {
    let fx = Fixture::new("history-superseded");
    let state = fx.state();
    // Two failed attempts at the SAME selection (equal `selection-source`),
    // then one for a different selection. The newer alpha record already
    // names everything alpha still owes, so the older one is superseded.
    append_run(&state, &run_record("alpha", &["alpha"]));
    append_run(&state, &run_record("alpha", &["alpha", "beta"]));
    append_run(&state, &run_record("beta", &["beta"]));

    let rows = history::prune(&state, true).unwrap();
    let superseded = common::find_row(&rows, "1", "pruned").expect("older alpha pointer pruned");
    assert!(
        superseded.reason.starts_with("superseded-resume-pointer"),
        "{}",
        superseded.reason
    );
    assert!(
        common::find_row(&rows, "2", "keep").is_some(),
        "the newest alpha resume pointer survives"
    );
    assert!(
        common::find_row(&rows, "3", "keep").is_some(),
        "a different selection keeps its own pointer"
    );
    let (records, _) = RunHistory::read(&state).unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(
        records[0].continuation.remaining.len(),
        2,
        "the surviving alpha pointer is the newer, wider one"
    );
}

#[test]
fn a_foreign_format_history_row_refuses_the_verbs_that_must_not_guess() {
    let fx = Fixture::new("history-foreign-format");
    let state = fx.state();
    append_run(&state, &run_record("alpha", &[]));
    append_run(&state, &run_record("beta", &[]));

    // Rewrite the SECOND row's marker to a grammar this build does not
    // render, leaving the first intact — so the tolerant read has one row it
    // can use and one it must report.
    let path = RunHistory::path(&state);
    let text = std::fs::read_to_string(&path).unwrap();
    let found = format!("\"format\":{}", gsa_model::RECORD_FORMAT);
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    assert_eq!(lines.len(), 2, "two stored rows: {text}");
    lines[1] = lines[1].replacen(&found, "\"format\":99", 1);
    assert!(
        lines[1].contains("\"format\":99"),
        "the fixture must rewrite the marker"
    );
    std::fs::write(&path, format!("{}\n", lines.join("\n"))).unwrap();

    // A listing NAMES the offender and keeps going: an unreadable row is not
    // an absent one (rule 71), and the rows before it survive.
    let (rows, corrupt) = history::list_rows_with_corrupt(&state).unwrap();
    assert_eq!(rows.len(), 1, "the readable row still lists: {corrupt:?}");
    assert_eq!(corrupt.len(), 1, "{corrupt:?}");
    assert!(
        corrupt[0].detail.contains("record format 99"),
        "the report names the grammar: {}",
        corrupt[0].detail
    );

    // The verbs that would RENUMBER over the hole refuse instead, so a run id
    // can never silently mean a different run.
    let before = std::fs::read(&path).unwrap();
    let error = history::show(&state, 1).expect_err("--show must refuse");
    assert!(error.contains("run history is unreadable"), "{error}");
    assert!(
        error.contains("record format 99"),
        "the refusal names the grammar it found: {error}"
    );
    let error = history::prune(&state, true).expect_err("--prune must refuse");
    assert!(error.contains("run history is unreadable"), "{error}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "a refused prune never renumbers or compacts the store"
    );
}

#[test]
fn log_retention_keeps_the_newest_per_stem() {
    let fx = Fixture::new("hygiene-logs");
    let logs = fx.state_dir.join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    // Explicit mtimes (no sleeps): newer files get larger timestamps.
    for (name, stamp) in [
        ("alpha.log", 400),
        ("alpha.log.1", 300),
        ("alpha.log.2", 200),
        ("alpha.log.3", 100),
        ("alpha.log.4", 50),
        ("beta.log", 150),
    ] {
        let path = logs.join(name);
        std::fs::write(&path, format!("content of {name}\n")).unwrap();
        common::set_mtime(&path, stamp);
    }
    std::fs::write(logs.join("notes.txt"), "not a log\n").unwrap();

    let entries = hygiene::log_entries(&fx.state_dir);
    let names: Vec<String> = entries
        .iter()
        .map(|e| e.path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec![
            "alpha.log",
            "alpha.log.1",
            "alpha.log.2",
            "alpha.log.3",
            "alpha.log.4",
            "beta.log",
        ],
        "rotated siblings share the stem; newest first; non-logs excluded"
    );
    assert!(entries.iter().all(|e| e.pkg == "alpha" || e.pkg == "beta"));

    // Dry-run plans per file and removes nothing.
    let plan = hygiene::prune_logs(&fx.state_dir, 2, false);
    common::assert_row_grammar(&plan);
    assert_eq!(
        common::rows_with(&plan, &logs.join("alpha.log").display().to_string(), "keep").len(),
        1
    );
    assert_eq!(
        common::rows_with(
            &plan,
            &logs.join("alpha.log.2").display().to_string(),
            "prune"
        )
        .len(),
        1
    );
    assert!(logs.join("alpha.log.4").exists(), "dry-run removes nothing");

    // Applied: the two newest per stem survive.
    let rows = hygiene::prune_logs(&fx.state_dir, 2, true);
    assert!(common::has_row(
        &rows,
        &logs.join("alpha.log").display().to_string(),
        "keep"
    ));
    assert!(common::has_row(
        &rows,
        &logs.join("alpha.log.2").display().to_string(),
        "pruned"
    ));
    for kept in ["alpha.log", "alpha.log.1", "beta.log"] {
        assert!(logs.join(kept).exists(), "{kept} kept");
    }
    for gone in ["alpha.log.2", "alpha.log.3", "alpha.log.4"] {
        assert!(!logs.join(gone).exists(), "{gone} pruned");
    }
    assert!(
        logs.join("notes.txt").exists(),
        "non-logs are never touched"
    );
}

#[test]
fn tail_lines_reads_the_tail() {
    let fx = Fixture::new("hygiene-tail");
    let logs = fx.state_dir.join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let log = logs.join("alpha.log");
    let body: String = (1..=30).map(|n| format!("line-{n}\n")).collect();
    std::fs::write(&log, body).unwrap();

    let mut output = Vec::new();
    hygiene::LogTail::open(&log)
        .unwrap()
        .write_rows(&mut output, |_| "alpha tail".to_owned())
        .unwrap();
    let expected: String = (11..=30)
        .map(|n| format!("alpha tail line-{n}\n"))
        .collect();
    assert_eq!(
        output,
        expected.as_bytes(),
        "the last {} lines",
        hygiene::TAIL_LINES
    );
    assert_eq!(hygiene::LOG_KEEP_DEFAULT, 3);

    let error = hygiene::LogTail::open(&logs.join("absent.log")).expect_err("missing log");
    assert!(error.contains("cannot read"), "{error}");
}

#[test]
fn tail_lines_reports_truncation_after_validation() {
    let fx = Fixture::new("hygiene-tail-truncated");
    let log = fx.state_dir.join("alpha.log");
    std::fs::write(&log, b"first\nsecond\n").unwrap();
    let mut tail = hygiene::LogTail::open(&log).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(log)
        .unwrap()
        .set_len(6)
        .unwrap();

    let mut output = Vec::new();
    let error = tail
        .write_rows(&mut output, |_| "alpha tail".to_owned())
        .expect_err("the second row was truncated");
    assert!(matches!(
        error,
        hygiene::LogTailWriteError::Source(error)
            if error.kind() == std::io::ErrorKind::UnexpectedEof
    ));
    assert_eq!(output, b"alpha tail first\n");
}

/// A run that never reached the history store is still answerable (contract
/// §J.1 `runs/current` + `run.open`/`run.closed`): the run lock says whether
/// it is alive, and the missing record says it will never be listed from the
/// store. This is the recovery user's "was a run in flight?" answer.
#[test]
fn a_run_without_a_record_is_listed_as_in_progress_then_died() {
    let fx = Fixture::new("history-unfinished");
    let state = fx.state();
    append_run(&state, &run_record("alpha", &[]));
    let runs = state.path().join("runs");
    let dir = runs.join("77-7");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("run.open"), "pid=1 epoch=1700\n").unwrap();
    std::fs::write(dir.join("alpha.started"), "pid=9 epoch=1700 log-offset=0\n").unwrap();
    std::fs::write(runs.join("current"), "77-7\n").unwrap();

    // No lock file: the run.open pid is the fallback (pid 1 exists here).
    let rows = history::list_rows(&state).unwrap();
    common::assert_row_grammar(&rows);
    assert_eq!(rows.len(), 2, "the recorded run plus the unfinished one");
    assert_eq!(rows[1].subject, "77-7");
    assert_eq!(rows[1].action, "in-progress");
    assert!(rows[1].reason.contains("lanes=1"), "{}", rows[1].reason);

    // A held run lock is the exact signal: release it and the run is dead.
    std::fs::create_dir_all(state.path().join("locks")).unwrap();
    let lock = gsa_sched::lock::acquire_run_lock_file(
        &state.path().join("locks").join("run.lock"),
        "test",
    )
    .unwrap();
    assert_eq!(history::list_rows(&state).unwrap()[1].action, "in-progress");
    drop(lock);
    let rows = history::list_rows(&state).unwrap();
    assert_eq!(rows[1].action, "died");
    assert!(
        rows[1].reason.contains("markers=runs/77-7"),
        "{}",
        rows[1].reason
    );

    // `-Mh --prune` retires a died run's kept evidence, never a live one.
    let keep = history::prune(&state, false).unwrap();
    assert!(keep.iter().any(|r| r.action == "prune"
        && r.subject == "77-7"
        && r.reason.contains("died-run markers")));
    history::prune(&state, true).unwrap();
    assert!(!dir.exists(), "the died run's directory is retired");

    // A closed run recorded itself, so it never appears as unfinished.
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("run.open"), "pid=1 epoch=1700\n").unwrap();
    std::fs::write(dir.join("run.closed"), "epoch=1701\n").unwrap();
    assert_eq!(history::list_rows(&state).unwrap().len(), 1);
}
