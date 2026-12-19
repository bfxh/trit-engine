//! The `trit-editor` command line binary: a thin wrapper around [`trit_editor::cli::run`].
//!
//! Prints the outcome's standard output and exits with its exit code, or prints
//! the error on standard error and exits with [`trit_editor::CliError::exit_code`].

use std::io::{self, Write as _};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match trit_editor::cli::run(&args) {
        Ok(outcome) => {
            let mut stdout = io::stdout().lock();
            if stdout.write_all(outcome.stdout.as_bytes()).is_err() {
                return ExitCode::from(1);
            }
            let _ = stdout.flush();
            exit_code(outcome.exit_code)
        }
        Err(error) => {
            eprintln!("trit-editor: {error}");
            exit_code(error.exit_code())
        }
    }
}

/// Convert a small non-negative exit code into a process [`ExitCode`].
fn exit_code(code: i32) -> ExitCode {
    u8::try_from(code).map_or(ExitCode::FAILURE, ExitCode::from)
}
