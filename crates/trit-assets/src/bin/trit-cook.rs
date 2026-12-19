//! `trit-cook` command-line binary.
//!
//! Delegates to [`trit_assets::cli::run`], writes the outcome's stdout, prints
//! errors to stderr and exits with the outcome or error exit code.

fn main() {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let code = match trit_assets::cli::run(&args) {
        Ok(outcome) => {
            if !outcome.stdout.is_empty() {
                use std::io::Write as _;
                let mut stdout = std::io::stdout().lock();
                let _ = stdout
                    .write_all(outcome.stdout.as_bytes())
                    .and_then(|()| stdout.flush());
            }
            outcome.exit_code
        }
        Err(error) => {
            eprintln!("{error}");
            error.exit_code()
        }
    };
    std::process::exit(code);
}
