//! The `byteburrow` binary: the server (default) and its admin/migration
//! subcommands. All logic lives in the lib's `cli` module.

use clap::Parser;
use std::process::ExitCode;

// No `#[tokio::main]`: `cli::main` builds the runtime each command needs.
fn main() -> ExitCode {
    match byteburrow::cli::main(byteburrow::cli::Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // `{:#}` prints the cause chain; config errors never carry secret
            // values (see `Config::from_env`).
            eprintln!("Error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
