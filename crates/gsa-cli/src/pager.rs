//! Build-user review pager. Only terminal-safe content may reach less.
use std::io::Write;
use std::process::{Command, Stdio};

pub(crate) fn display(
    page: &str,
    out: &mut dyn Write,
    terminal: bool,
    destination: Stdio,
) -> std::io::Result<()> {
    if terminal && !crate::style::term_is_dumb() {
        // less reads commands from the controlling tty. -F exits on a short
        // page, -X keeps the text visible and -R preserves bat's colors.
        if let Ok(mut child) = Command::new("less")
            .args(["-FRX", "-PReview recipe  •  q to return to GSA"])
            .env_remove("LESS")
            .env_remove("LESSOPEN")
            .env_remove("LESSCLOSE")
            .env("LESSSECURE", "1")
            .env("LESSHISTFILE", "-")
            .stdout(destination)
            .stdin(Stdio::piped())
            .spawn()
        {
            let result = child
                .stdin
                .take()
                .expect("piped pager input")
                .write_all(page.as_bytes());
            let status = child.wait()?;
            if !status.success() {
                return Err(std::io::Error::other(format!(
                    "recipe pager exited {status}"
                )));
            }
            // q can close the reader before the last bytes are written.
            return match result {
                Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
                other => other,
            };
        }
    }
    out.write_all(page.as_bytes())
}
