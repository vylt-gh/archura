#[cfg(target_os = "macos")]
use anyhow::Context;
use anyhow::{Result, bail};
use std::io::Write;
use std::process::{Command, Stdio};

/// Copies arbitrary MIME bytes (e.g. `image/png`, `text/html`, `image/svg+xml`, `text/plain`)
/// to the system clipboard cleanly across Wayland (`wl-copy`), X11 (`xclip`), and macOS (`pbcopy`).
pub fn copy_to_clipboard(mime: &str, bytes: &[u8]) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        if std::env::var("WAYLAND_DISPLAY").is_ok()
            && let Ok(mut child) = Command::new("wl-copy")
                .args(["--type", mime])
                .stdin(Stdio::piped())
                .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(bytes)?;
            }
            let status = child.wait()?;
            if status.success() {
                return Ok(());
            }
        }

        if let Ok(mut child) = Command::new("xclip")
            .args(["-selection", "clipboard", "-t", mime])
            .stdin(Stdio::piped())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(bytes)?;
            }
            let status = child.wait()?;
            if status.success() {
                return Ok(());
            }
        }
        bail!("clipboard copy failed (install `wl-copy` on Wayland or `xclip` on X11)")
    }

    #[cfg(target_os = "macos")]
    {
        let mut child = Command::new("pbcopy")
            .stdin(Stdio::piped())
            .spawn()
            .context("failed to spawn pbcopy")?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(bytes)?;
        }
        let status = child.wait()?;
        if status.success() {
            return Ok(());
        }
        bail!("pbcopy exited with {status}")
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (mime, bytes);
        bail!("native clipboard copy not implemented on this OS")
    }
}
