//! Presentation hook for library diagnostics written directly to the terminal.
//! Data channels and captured diagnostic buffers retain their own formats.

use std::sync::OnceLock;

#[derive(Clone, Copy)]
pub enum Severity {
    Note,
    Warning,
    Error,
}

type Formatter = fn(Severity, &str) -> String;
static FORMATTER: OnceLock<Formatter> = OnceLock::new();

/// Install the frontend's human renderer for this process.
pub fn set_formatter(formatter: Formatter) {
    let _ = FORMATTER.set(formatter);
}

/// Format a terminal diagnostic whose plain-text spelling predates the frontend.
pub fn render(severity: Severity, message: &str, legacy_line: &str) -> String {
    match FORMATTER.get() {
        Some(format) => format(severity, message),
        None => legacy_line.to_owned(),
    }
}

pub fn emit(severity: Severity, message: &str, legacy_line: &str) {
    eprintln!("{}", render(severity, message, legacy_line));
}

/// Format a conventional severity label when no frontend renderer is installed.
pub fn line(severity: Severity, message: &str) -> String {
    match FORMATTER.get() {
        Some(format) => format(severity, message),
        None => {
            let label = match severity {
                Severity::Note => "note",
                Severity::Warning => "warning",
                Severity::Error => "error",
            };
            format!("{label}: {message}")
        }
    }
}

pub fn note(message: &str) {
    eprintln!("{}", line(Severity::Note, message));
}

pub fn warning(message: &str) {
    eprintln!("{}", line(Severity::Warning, message));
}
