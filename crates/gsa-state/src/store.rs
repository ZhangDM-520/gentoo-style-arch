//! The append-only JSONL line store all three side-car databases share.
//!
//! One file per store; every logical change is one JSON line appended whole.
//! Writes pass the fd-based write-time ownership gate (§J.5), which hands
//! back the checked handle they append through, and
//! terminate a truncated tail first, so a later row never rides on the same
//! line as a partial one. Reads are corruption-tolerant (§J.5's failure
//! class): a line that does not parse — including a truncated final line
//! with no newline — is skipped and reported by name, and every row before
//! it is kept. That tolerance is the whole reason the format is plain
//! append-only JSONL rather than a database page file. Appended rows are
//! durable only after a later repair pass has re-read the store (no fsync
//! on purpose): a power loss may silently drop the tail, and a vanished
//! row is not a "corrupt line" a reader ever notices.

use std::io::Write;
use std::path::Path;

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::ownership::{ownership_gate, StateError};

/// One line a read could not use. `name` is derived leniently from the raw
/// line (the archive filename, recipe id, or key it looks like) so a health
/// report can name the offender instead of quoting bytes at the operator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CorruptLine {
    pub store: String,
    /// 1-based line number in the store file.
    pub line: usize,
    /// The offender's best-effort name (empty when nothing can be derived).
    pub name: String,
    pub detail: String,
    /// For an unterminated FINAL line only: the byte length of the complete
    /// rows before it. The bytes after it never formed a row, so dropping
    /// them loses no data — which is why the refusal can name an exact
    /// remedy instead of asking the operator to guess (round-3 audit,
    /// STD-R3-02).
    pub keep_bytes: Option<u64>,
    /// The file the row lives in, so a refusal can name a command the
    /// operator can actually run (the `store` field is a prose label).
    pub path: String,
}

impl CorruptLine {
    /// The one refusal a READER owes when a store has unusable lines: an
    /// unreadable line is not an absent one (rule 71), and a surface that
    /// folded the surviving rows as the whole truth misreported state as
    /// fact (blind-review 2026-11-11: `-Qb` resurrected pruned rows from a
    /// truncated index and `-Ma` called it clean).
    ///
    /// `None` for an intact store, so the clean path costs one emptiness
    /// test. The message names every offender and the one probe that
    /// explains the file.
    ///
    /// When the ONLY offender is an unterminated final line, the message
    /// also names the exact repair: that line never formed a row, so its
    /// bytes are not data, and the store refuses to guess for the operator
    /// (round-3 audit, STD-R3-02 — the repairing verb is itself gated on
    /// this read, so a refusal that named no remedy left the store
    /// unrepairable). A deliberately truncated store is textually identical
    /// and still refuses: the remedy is handed to a human, never applied.
    pub fn refusal(corrupt: &[CorruptLine], what: &str) -> Option<String> {
        if corrupt.is_empty() {
            return None;
        }
        let lines: Vec<String> = corrupt.iter().map(CorruptLine::render).collect();
        let remedy = match corrupt[0].remedy() {
            Some(text) if corrupt.len() == 1 => format!("; {text}"),
            _ => String::new(),
        };
        Some(format!(
            "{what} is unreadable: {} — the surviving rows are not the whole truth, so nothing is reported; inspect it with 'gsa --local-db-check health'{}{remedy}",
            lines.join("; "),
            if corrupt.len() > 1 { " (all offenders listed)" } else { "" }
        ))
    }

    /// The exact repair for THIS row, when one can be named: only an
    /// unterminated final line has one, because its bytes never formed a row.
    /// A deliberately truncated store is textually identical and still
    /// refuses — the remedy is handed to a human, never applied.
    ///
    /// ONE derivation: [`refusal`](Self::refusal) and the doctor's
    /// corrupt-row finding both read it, so a remedy cannot exist in the
    /// refusal and go missing from the diagnosis that must offer it
    /// (R2-vera-3: `-Q` refused naming the row while `-Md` called the state
    /// clean).
    pub fn remedy(&self) -> Option<String> {
        self.keep_bytes.map(|keep| {
            format!(
                "line {} never completed, so no row is lost by dropping it: \
                 'sudo -n truncate -s {keep} {}' then re-run",
                self.line, self.path
            )
        })
    }

    /// The detail half of [`render`](Self::render): `<name> line <n>: <detail>`.
    /// The row grammars that already carry the family as the action column
    /// (`corrupt-row`) print THIS, so the word is never doubled
    /// (`corrupt-row corrupt-row …`), and the two spellings cannot drift
    /// because `render` composes itself from it.
    pub fn detail_line(&self) -> String {
        let name = if self.name.is_empty() {
            format!("line-{}", self.line)
        } else {
            self.name.clone()
        };
        format!("{name} line {}: {}", self.line, self.detail)
    }

    /// The health-report row (contract §E.2-ish prose: kind name detail…).
    pub fn render(&self) -> String {
        format!("corrupt-row {} {}", self.store, self.detail_line())
    }
}

/// Derive a name from a raw line without parsing it: the first interesting
/// JSON string field wins (`archive` → file name, then `recipe_id`, `pkg`,
/// `key`). Best effort — an unnamed corrupt row is reported as `line-N`.
pub(crate) fn derive_name(line: &str) -> String {
    for field in ["archive", "recipe_id", "pkgbase", "pkg", "key", "name"] {
        let needle = format!("\"{field}\":\"");
        if let Some(pos) = line.find(&needle) {
            let rest = &line[pos + needle.len()..];
            if let Some(end) = rest.find('"') {
                let value = &rest[..end];
                if field == "archive" {
                    return value
                        .rsplit('/')
                        .next()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(value)
                        .to_string();
                }
                return value.to_string();
            }
        }
    }
    String::new()
}

/// Append one JSON line to the store file: gate (§J.5), terminate a
/// truncated tail, then one `write(2)` of the complete line.
pub(crate) fn append_json<T: Serialize>(
    path: &Path,
    value: &T,
    err: &mut dyn Write,
) -> Result<(), StateError> {
    let line = serde_json::to_string(value)
        .map_err(|e| StateError::Io(format!("cannot serialize row for {}: {e}", path.display())))?;
    append_line(path, &line, err)
}

/// Append one already-serialized line (the fixture-visible seam keeps this
/// in `store` so every write site shares the gate and the tail repair).
pub(crate) fn append_line(path: &Path, line: &str, err: &mut dyn Write) -> Result<(), StateError> {
    let mut file = ownership_gate(path, err)?;
    // A truncated tail (a prior write that died mid-line) must not swallow
    // this row: terminate it first so this row starts on its own line. The
    // tail is read through the gated fd itself — a path read here would
    // re-open the check-then-use window the gate just closed.
    let mut prefix = String::new();
    {
        use std::io::{Read, Seek, SeekFrom};
        let mut last = [0u8; 1];
        if file.seek(SeekFrom::End(-1)).is_ok()
            && file.read_exact(&mut last).is_ok()
            && last[0] != b'\n'
        {
            prefix.push('\n');
        }
    }
    let payload = format!("{prefix}{line}\n");
    file.write_all(payload.as_bytes()).map_err(|e| {
        StateError::Io(format!(
            "cannot append to state file {} ({e}) — pass --state-dir PATH or set GSA_STATE_DIR",
            path.display()
        ))
    })
}

/// Atomically replace a store file through `ownership_gate` (§J.5):
/// validates/quarantines/refuses symlinks on `path`, stages a fresh file via
/// `O_CREAT | O_EXCL` (`create_new`), syncs, and renames over `path`.
pub(crate) fn replace_lines(
    path: &Path,
    lines: &[String],
    err: &mut dyn Write,
) -> Result<(), StateError> {
    drop(ownership_gate(path, err)?);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let base = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "state".to_string());
    let tmp = path.with_file_name(format!("{base}.tmp.{}.{stamp}", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&tmp)
        .map_err(|e| StateError::Io(format!("cannot stage {}: {e}", tmp.display())))?;
    let mut body = String::new();
    for line in lines {
        body.push_str(line);
        body.push('\n');
    }
    if let Err(e) = file
        .write_all(body.as_bytes())
        .and_then(|()| file.sync_all())
    {
        let _ = std::fs::remove_file(&tmp);
        return Err(StateError::Io(format!(
            "cannot stage {}: {e}",
            tmp.display()
        )));
    }
    drop(file);
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        StateError::Io(format!("cannot publish {}: {e}", path.display()))
    })
}

/// The decoded result of one store read: usable rows plus every line that
/// could not be used (skipped, never fatal — corruption-tolerant reads).
pub struct StoreRead<T> {
    pub rows: Vec<T>,
    pub corrupt: Vec<CorruptLine>,
}

/// Read a JSONL store. A missing file is the empty store (a clean checkout
/// has no side-car history); an unterminated final line is a truncated tail
/// (reported, and the rows before it survive).
pub(crate) fn read_json<T: DeserializeOwned>(
    path: &Path,
    store: &str,
) -> Result<StoreRead<T>, StateError> {
    let mut out = StoreRead {
        rows: Vec::new(),
        corrupt: Vec::new(),
    };
    let bytes = match std::fs::read(path) {
        // Absent store: the file does not exist. A NON-DIRECTORY at any path
        // component is a BROKEN store and refuses (rule 71) — a reader that
        // answered "clean and empty" over `index/` being a file reported
        // state as fact (round-3 audit, STD-R3-01). The one exception, a
        // state ROOT that is itself a regular file, is answered by the
        // user-sets read (`select::load_user_sets_at`), so the state-root
        // gate keeps owning that record-bearing refusal (run-record §3).
        Ok(bytes) => bytes,
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                && matches!(
                    std::fs::symlink_metadata(path),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound
                ) =>
        {
            return Ok(out);
        }
        Err(e) => {
            return Err(StateError::Io(format!(
                "cannot read state file {} ({e})",
                path.display()
            )))
        }
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text.split('\n').collect();
    // The element after the last newline: empty when the file ends cleanly,
    // otherwise a truncated tail line (no terminator — never parseable).
    let tail = lines.pop().unwrap_or("");
    if !tail.is_empty() {
        out.corrupt.push(CorruptLine {
            store: store.to_string(),
            line: lines.len() + 1,
            name: derive_name(tail),
            detail: "truncated tail line (no terminator)".to_string(),
            // `text` is a lossy view, so the offset is only exact when the
            // bytes were valid UTF-8; otherwise the remedy is left unnamed
            // rather than naming a spot that would cut a row.
            keep_bytes: std::str::from_utf8(&bytes)
                .ok()
                .map(|clean| (clean.len() - tail.len()) as u64),
            path: path.display().to_string(),
        });
    }
    for (idx, raw) in lines.iter().enumerate() {
        if raw.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<T>(raw) {
            Ok(row) => out.rows.push(row),
            Err(e) => out.corrupt.push(CorruptLine {
                store: store.to_string(),
                line: idx + 1,
                name: derive_name(raw),
                detail: e.to_string(),
                keep_bytes: None,
                path: path.display().to_string(),
            }),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Serialize, Deserialize, Debug, PartialEq)]
    struct Row {
        name: String,
        n: u32,
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("gsa-state-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("store.jsonl")
    }

    #[test]
    fn round_trip_rows() {
        let path = scratch("roundtrip");
        let mut err = Vec::new();
        append_json(
            &path,
            &Row {
                name: "a".into(),
                n: 1,
            },
            &mut err,
        )
        .unwrap();
        append_json(
            &path,
            &Row {
                name: "b".into(),
                n: 2,
            },
            &mut err,
        )
        .unwrap();
        let read: StoreRead<Row> = read_json(&path, "test").unwrap();
        assert_eq!(read.rows.len(), 2);
        assert!(read.corrupt.is_empty());
    }

    #[test]
    fn a_truncated_tail_never_loses_the_rows_before_it() {
        let path = scratch("truncated");
        let mut err = Vec::new();
        append_json(
            &path,
            &Row {
                name: "a".into(),
                n: 1,
            },
            &mut err,
        )
        .unwrap();
        append_json(
            &path,
            &Row {
                name: "b".into(),
                n: 2,
            },
            &mut err,
        )
        .unwrap();
        // Truncate mid-line: the second row's line loses its tail bytes and
        // its newline.
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() - 4]).unwrap();
        let read: StoreRead<Row> = read_json(&path, "test").unwrap();
        assert_eq!(
            read.rows,
            vec![Row {
                name: "a".into(),
                n: 1
            }],
            "every complete row before the truncation survives"
        );
        assert_eq!(read.corrupt.len(), 1);
        assert_eq!(
            read.corrupt[0].detail,
            "truncated tail line (no terminator)"
        );
        // The next write is not swallowed by the fragment: the store
        // terminates the tail first and the new row reads back cleanly.
        append_json(
            &path,
            &Row {
                name: "c".into(),
                n: 3,
            },
            &mut err,
        )
        .unwrap();
        let read: StoreRead<Row> = read_json(&path, "test").unwrap();
        assert_eq!(
            read.rows,
            vec![
                Row {
                    name: "a".into(),
                    n: 1
                },
                Row {
                    name: "c".into(),
                    n: 3
                }
            ]
        );
    }

    #[test]
    fn a_corrupt_line_is_named_and_skipped() {
        let path = scratch("corrupt");
        let mut err = Vec::new();
        append_json(
            &path,
            &Row {
                name: "a".into(),
                n: 1,
            },
            &mut err,
        )
        .unwrap();
        append_line(
            &path,
            r#"{"name":"bogus-1.0-1-any.pkg.tar.zst","n":2"#,
            &mut err,
        )
        .unwrap(); // truncated JSON, but newline-terminated
        append_json(
            &path,
            &Row {
                name: "c".into(),
                n: 3,
            },
            &mut err,
        )
        .unwrap();
        let read: StoreRead<Row> = read_json(&path, "test").unwrap();
        assert_eq!(read.rows.len(), 2);
        assert_eq!(read.corrupt.len(), 1);
        assert_eq!(read.corrupt[0].line, 2);
        assert_eq!(read.corrupt[0].name, "bogus-1.0-1-any.pkg.tar.zst");
        assert!(read.corrupt[0].render().contains("corrupt-row test"));
    }

    /// STD-R3-02: a torn tail is refused, but the refusal must name a repair
    /// the operator can actually run — and that repair must leave a store
    /// that reads clean. Asserting the text alone would pass over a command
    /// that cuts a row, so the test RUNS the named offset.
    #[test]
    fn a_torn_tail_refusal_names_a_repair_that_heals_the_store() {
        let path = scratch("torn-remedy");
        let mut err = Vec::new();
        for n in 1..=3u32 {
            append_json(
                &path,
                &Row {
                    name: format!("row-{n}"),
                    n,
                },
                &mut err,
            )
            .unwrap();
        }
        let complete = std::fs::read(&path).unwrap();
        let mut torn = complete.clone();
        torn.extend_from_slice(b"{\"name\":\"half");
        std::fs::write(&path, &torn).unwrap();

        let read: StoreRead<Row> = read_json(&path, "test").unwrap();
        let refusal = CorruptLine::refusal(&read.corrupt, "the key-value store")
            .expect("a torn tail is refused");
        assert!(
            refusal.contains("truncate -s "),
            "the refusal must name the repair: {refusal}"
        );
        assert!(
            refusal.contains(&path.display().to_string()),
            "the repair must name the real file, not a prose label: {refusal}"
        );
        let keep = read.corrupt[0]
            .keep_bytes
            .expect("an unterminated tail carries its offset");
        assert_eq!(keep, complete.len() as u64, "the offset keeps every row");

        // Run the named repair: the store reads clean and no row was lost.
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_len(keep).unwrap();
        drop(file);
        let healed: StoreRead<Row> = read_json(&path, "test").unwrap();
        assert!(healed.corrupt.is_empty(), "the named repair must heal it");
        assert_eq!(healed.rows.len(), 3, "the repair must not cut a row");
    }

    /// The remedy is offered for a torn tail ONLY, and the engine never
    /// applies it. An interior corrupt row — a complete line that does not
    /// parse — is refused with no command, because truncating anywhere would
    /// destroy rows that are still good.
    #[test]
    fn an_interior_corrupt_row_offers_no_truncation() {
        let interior = scratch("interior");
        let mut err = Vec::new();
        append_json(
            &interior,
            &Row {
                name: "ok".into(),
                n: 1,
            },
            &mut err,
        )
        .unwrap();
        append_line(&interior, "{not json", &mut err).unwrap();
        let read: StoreRead<Row> = read_json(&interior, "test").unwrap();
        assert!(read.corrupt[0].keep_bytes.is_none());
        let refusal = CorruptLine::refusal(&read.corrupt, "the key-value store").unwrap();
        assert!(
            !refusal.contains("truncate -s "),
            "an interior corrupt row must not be handed a truncation: {refusal}"
        );
    }

    /// The ambiguous case the audit flagged: `truncate -s 70%` also leaves one
    /// unterminated line, so it is textually identical to a torn tail. The
    /// answer is option (b) of STD-R3-02 — still a refusal, with the exact
    /// repair named for a human and nothing applied. What must NEVER happen is
    /// the rejection the finding warned about: folding the survivors as fact.
    #[test]
    fn a_truncated_store_stays_a_refusal_and_is_never_folded() {
        let path = scratch("truncated-store");
        let mut err = Vec::new();
        for n in 1..=3u32 {
            append_json(
                &path,
                &Row {
                    name: format!("row-{n}"),
                    n,
                },
                &mut err,
            )
            .unwrap();
        }
        let bytes = std::fs::read(&path).unwrap();
        // 70% is the shape the audit reproduced: it cuts mid-line.
        let cut = bytes.len() * 7 / 10;
        std::fs::write(&path, &bytes[..cut]).unwrap();
        let read: StoreRead<Row> = read_json(&path, "test").unwrap();
        let refusal = CorruptLine::refusal(&read.corrupt, "the key-value store")
            .expect("a truncated store is refused, never folded");
        assert!(refusal.contains("nothing is reported"));
        let keep = read.corrupt[0]
            .keep_bytes
            .expect("a torn tail has an offset");
        assert!(
            keep < cut as u64,
            "the offset must land before the cut, not at it: {keep} vs {cut}"
        );
        // Nothing was written: the refusal is a read-side answer.
        assert_eq!(std::fs::read(&path).unwrap().len(), cut);
    }
}
