//! Confirmation gate for destructive commands (`fixtures`, `migrate down`,
//! `fresh`, `refresh`, `reset` — all of them drop tables or columns).

use anyhow::{Context, bail};
use clap::Args;
use std::io::{BufRead, IsTerminal, Write};

#[derive(Debug, Args)]
pub struct Confirm {
    /// Confirm the destructive operation (required when stdin is not a
    /// terminal; on a terminal you are asked instead)
    #[arg(long)]
    pub yes: bool,
}

impl Confirm {
    /// Go ahead with `action` only if `--yes` was given or, on a terminal,
    /// the user types `yes`. Without a terminal it always refuses.
    pub fn check(&self, action: &str) -> anyhow::Result<()> {
        decide(self.yes, std::io::stdin().is_terminal(), action, || {
            let mut stderr = std::io::stderr();
            write!(stderr, "This will {action}. Type 'yes' to continue: ")?;
            stderr.flush()?;
            let mut answer = String::new();
            std::io::stdin().lock().read_line(&mut answer)?;
            Ok(answer)
        })
    }
}

/// The pure decision behind [`Confirm::check`]; `ask` prompts and returns
/// the typed answer.
pub(super) fn decide(
    yes: bool,
    is_tty: bool,
    action: &str,
    ask: impl FnOnce() -> std::io::Result<String>,
) -> anyhow::Result<()> {
    if yes {
        return Ok(());
    }
    if !is_tty {
        bail!("refusing to {action} without --yes");
    }
    let answer = ask().context("reading the confirmation")?;
    if answer.trim() != "yes" {
        bail!("aborted: not confirmed");
    }
    Ok(())
}
