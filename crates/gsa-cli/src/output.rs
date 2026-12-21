//! Output modes: human (TTY default) vs machine (capture default).
//!
//! Owner decision 2026-10-23: the DEFAULT surface is human-easy-to-read (the
//! fish-era vocabulary: `✓ pkg (3m07s)`, icons, live dashboard); the concise
//! determinate surface moves into a machine mode whose every streamed line
//! carries an explicit level and direct-action shape:
//!
//! ```text
//! INFO lane-done pkg=ghostty-git status=succeeded rc=0 dur=237
//! WARNING lane-failed pkg=vtk status=failed rc=1 dur=2145 action=inspect-log log=/var/lib/gsa/logs/vtk.log
//! ```
//!
//! Decision rows keep their own stable grammar. Live `format: 2` run
//! records are printed in machine mode and for explicit plan previews. Mode selection: `--machine` forces; otherwise stdout being a TTY
//! picks human (a capture is a machine — this also keeps fixtures on stable
//! output). There is no `--human` flag (H2, 2026-10-28): human is the
//! default surface, never an opt-in.

use std::io::IsTerminal;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Human,
    Machine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Warning,
    Error,
}

impl Level {
    pub fn tag(self) -> &'static str {
        match self {
            Level::Info => "INFO",
            Level::Warning => "WARNING",
            Level::Error => "ERROR",
        }
    }
}

static MODE: OnceLock<Mode> = OnceLock::new();

/// Pin the mode once, at dispatch (an explicit `--machine`).
pub fn set_mode(mode: Mode) {
    let _ = MODE.set(mode);
}

/// The active mode: the pinned value, else stdout's tty-ness.
pub fn mode() -> Mode {
    match MODE.get() {
        Some(m) => *m,
        None if std::io::stdout().is_terminal() => Mode::Human,
        None => Mode::Machine,
    }
}

pub fn is_human() -> bool {
    mode() == Mode::Human
}

/// The meaning of an engine-owned human line.
#[derive(Clone, Copy)]
pub enum Line {
    Step,
    Prompt,
    Note,
    Warning,
    Error,
}

impl Line {
    fn decoration(self) -> (&'static str, crate::style::Role, bool) {
        use crate::style::Role;
        match self {
            Self::Step => (":: ", Role::Bold, false),
            Self::Prompt => ("==> ", Role::Bold, false),
            Self::Note => ("--> ", Role::Info, false),
            Self::Warning => ("warning: ", Role::DiagnosticWarning, true),
            Self::Error => ("error: ", Role::Fail, true),
        }
    }
}

/// Render human prose. For a multiline diagnostic, keep the continuation
/// text intact and limit the emphasis to its first line.
pub fn human_line(kind: Line, text: &str) -> String {
    human_line_with_color(kind, text, crate::style::enabled())
}

/// A worker that displays an interactive review uses the parent's resolved
/// color policy, since its own stdout carries frames instead of terminal text.
pub(crate) fn human_line_with_color(kind: Line, text: &str, color: bool) -> String {
    let (prefix, role, whole_line) = kind.decoration();
    if !whole_line {
        return format!("{}{text}", crate::style::paint_if(color, role, prefix));
    }
    let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
    let line = format!("{prefix}{first}");
    let mut rendered = crate::style::paint_if(color, role, &line).into_owned();
    if first.len() < text.len() {
        rendered.push('\n');
        rendered.push_str(rest);
    }
    rendered
}

/// Select human prose or preserve the call site's existing captured prefix.
pub fn legacy(kind: Line, prefix: &str, text: impl AsRef<str>) -> String {
    let text = text.as_ref();
    if is_human() {
        human_line(kind, text)
    } else {
        format!("{prefix}{text}")
    }
}

pub fn line(kind: Line, text: impl AsRef<str>) -> String {
    let prefix = match kind {
        Line::Step | Line::Prompt => "",
        Line::Note => "note: ",
        Line::Warning => "warning: ",
        Line::Error => "error: ",
    };
    legacy(kind, prefix, text)
}

pub(crate) fn init_diagnostics() {
    use gsa_model::diagnostic::{self, Severity};
    if is_human() {
        diagnostic::set_formatter(|severity, message| {
            let kind = match severity {
                Severity::Note => Line::Note,
                Severity::Warning => Line::Warning,
                Severity::Error => Line::Error,
            };
            human_line(kind, message)
        });
    }
}

/// Refusals still carry preformatted notes. Translate only their leading
/// diagnostic label, leaving unlabelled detail rows and captures verbatim.
pub(crate) fn refusal_note(text: &str) -> std::borrow::Cow<'_, str> {
    if is_human() {
        for (prefix, kind) in [
            ("gsa: ", Line::Error),
            ("error: ", Line::Error),
            ("warning: ", Line::Warning),
            ("note: ", Line::Note),
            ("hint: ", Line::Note),
        ] {
            if let Some(message) = text.strip_prefix(prefix) {
                return human_line(kind, message).into();
            }
        }
    }
    text.into()
}

/// Forward an engine diagnostic buffer at its final display boundary.
pub(crate) fn write_diagnostics(out: &mut dyn std::io::Write, bytes: &[u8]) {
    if is_human() {
        if let Ok(text) = std::str::from_utf8(bytes) {
            for line in text.split_inclusive('\n') {
                let (line, end) = line
                    .strip_suffix('\n')
                    .map_or((line, ""), |line| (line, "\n"));
                let _ = write!(out, "{}{end}", refusal_note(line));
            }
            return;
        }
    }
    let _ = out.write_all(bytes);
}

/// One machine line: `LEVEL event k=v k=v …` — values are space-free by
/// construction (callers quote/squeeze anything free-form into `_`).
pub fn kv_line(level: Level, event: &str, pairs: &[(&str, String)]) -> String {
    let mut line = format!("{} {}", level.tag(), event);
    for (k, v) in pairs {
        line.push(' ');
        line.push_str(k);
        line.push('=');
        line.push_str(v);
    }
    line
}

/// Machine-mode free-form values: squeeze runs of whitespace to `_` so the
/// `k=v` grammar stays one-line and field-splittable.
pub fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join("_")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kv_grammar_is_level_event_pairs() {
        let line = kv_line(
            Level::Warning,
            "lane-failed",
            &[
                ("pkg", "vtk".to_string()),
                ("rc", "1".to_string()),
                ("action", squash("inspect log now")),
            ],
        );
        assert_eq!(
            line,
            "WARNING lane-failed pkg=vtk rc=1 action=inspect_log_now"
        );
    }

    #[test]
    fn level_tags_are_the_contract_vocabulary() {
        assert_eq!(Level::Info.tag(), "INFO");
        assert_eq!(Level::Warning.tag(), "WARNING");
        assert_eq!(Level::Error.tag(), "ERROR");
    }
}
