//! Explicit setup for Finder installs. Keep the same database commands as source builds.
use anyhow::{Context, Result, bail};
use std::{path::Path, process::Command};
use tokio::runtime::Runtime;

pub fn ready(runtime: &Runtime, path: &Path, executable: &Path) -> Result<bool> {
    let result = prepare(runtime, path, executable);
    if let Err(error) = &result {
        let _ = Command::new("/usr/bin/osascript")
            .args([
                "-e",
                r#"on run argv
                display alert "Could not set up Smaller Talk" message (item 1 of argv) as critical
            end run"#,
            ])
            .arg(format!("{}\n\n{error:#}", path.display()))
            .status();
    }
    result
}

fn prepare(runtime: &Runtime, path: &Path, executable: &Path) -> Result<bool> {
    if !runtime.block_on(smaller_talk_database::needs_setup(path))? {
        return Ok(true);
    }
    let existing = path.try_exists()?;
    let (title, action) = if existing {
        ("Update your local chat database?", "Update Database")
    } else {
        ("Create your local chat database?", "Set Up")
    };
    // Ask outside the process so GPUI can initialize its own NSApplication subclass.
    let choice = Command::new("/usr/bin/osascript")
        .args(["-e", r#"on run argv
            set proceed to item 2 of argv
            set answer to display alert (item 1 of argv) message (item 3 of argv) buttons {"Quit", proceed} default button proceed
            return button returned of answer
        end run"#, title, action])
        .arg(format!("Quit any other copies of Smaller Talk before continuing.\n\n{}", path.display()))
        .output()?;
    if !choice.status.success() {
        bail!(
            "Cannot show setup dialog: {}",
            String::from_utf8_lossy(&choice.stderr)
        );
    }
    if String::from_utf8(choice.stdout)?.trim() != action {
        return Ok(false);
    }
    let run = |command: &str| -> Result<()> {
        let output = Command::new(executable)
            .arg(command)
            .output()
            .context("Could not start database setup")?;
        if !output.status.success() {
            bail!(
                "{command} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(())
    };
    if !existing {
        run("db-create")?;
    }
    run("db-migrate")?;
    Ok(true)
}
