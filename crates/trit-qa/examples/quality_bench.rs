//! Deterministic quality benchmark runner for the `trit-qa` crate.
//!
//! Runs the six workloads from [`trit_qa::bench::WORKLOADS`], prints one
//! key=value line per workload and evaluates wall-clock budgets:
//!
//! ```text
//! bench name=scene_roundtrip iters=8 elapsed_ms=12.345 ns_per_op=1543125.0 budget_ms=10000.0 within_budget=true
//! ```
//!
//! Usage:
//!
//! ```text
//! cargo run -p trit-qa --release --example quality_bench -- [OPTIONS]
//!
//! OPTIONS:
//!   --enforce-budget            exit with code 1 when a workload exceeds its budget
//!   --budget-scale <factor>     multiply every budget in milliseconds (default 1.0)
//!   --iterations-scale <factor> multiply every base iteration count (default 1.0)
//!   -h, --help                  print this help
//! ```
//!
//! Without `--enforce-budget` the exit code is always `0` (unless arguments are
//! invalid), so the tool can be used for ad-hoc measurements in debug builds.
//! `scripts/quality.ps1` and the CI quality job run the release build with
//! `--enforce-budget`.

use std::process::ExitCode;

use trit_qa::bench::{run_benchmarks, WORKLOADS};

const USAGE: &str = "\
quality_bench - deterministic trit-qa benchmark workloads

USAGE:
    cargo run -p trit-qa --release --example quality_bench -- [OPTIONS]

OPTIONS:
    --enforce-budget            exit with code 1 when any workload is over budget
    --budget-scale <factor>     multiply every budget in milliseconds (default 1.0)
    --iterations-scale <factor> multiply every base iteration count (default 1.0)
    -h, --help                  print this help

OUTPUT:
    bench name=<name> iters=<n> elapsed_ms=<ms> ns_per_op=<ns> budget_ms=<ms> within_budget=<true|false>
";

struct Options {
    enforce_budget: bool,
    budget_scale: f64,
    iteration_scale: f64,
}

fn parse_positive(flag: &str, value: &str) -> Result<f64, String> {
    let parsed: f64 = value
        .parse()
        .map_err(|_| format!("{flag}: invalid number {value:?}"))?;
    if !parsed.is_finite() || parsed <= 0.0 {
        return Err(format!(
            "{flag}: expected a positive finite number, got {value:?}"
        ));
    }
    Ok(parsed)
}

fn parse_args(args: &[String]) -> Result<Option<Options>, String> {
    let mut options = Options {
        enforce_budget: false,
        budget_scale: 1.0,
        iteration_scale: 1.0,
    };
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            "-h" | "--help" => return Ok(None),
            "--enforce-budget" => options.enforce_budget = true,
            "--budget-scale" | "--iterations-scale" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| format!("{arg} requires a value"))?;
                let parsed = parse_positive(arg, value)?;
                if arg == "--budget-scale" {
                    options.budget_scale = parsed;
                } else {
                    options.iteration_scale = parsed;
                }
                index += 1;
            }
            other => {
                if let Some(value) = other.strip_prefix("--budget-scale=") {
                    options.budget_scale = parse_positive("--budget-scale", value)?;
                } else if let Some(value) = other.strip_prefix("--iterations-scale=") {
                    options.iteration_scale = parse_positive("--iterations-scale", value)?;
                } else {
                    return Err(format!("unknown argument: {other}"));
                }
            }
        }
        index += 1;
    }
    Ok(Some(options))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let options = match parse_args(&args) {
        Ok(Some(options)) => options,
        Ok(None) => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            eprintln!("quality_bench: {message}");
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
    };

    println!("# trit-qa quality_bench: {} workloads", WORKLOADS.len());
    let reports = run_benchmarks(options.iteration_scale, options.budget_scale);
    let mut over_budget = 0usize;
    for report in &reports {
        println!("{}", report.to_line());
        if !report.within_budget() {
            over_budget += 1;
            eprintln!(
                "quality_bench: budget exceeded for {}: elapsed_ms={:.3} budget_ms={:.1}",
                report.name,
                report.elapsed_ms(),
                report.budget_ms
            );
        }
    }
    if options.enforce_budget && over_budget > 0 {
        eprintln!(
            "quality_bench: {over_budget} of {} workloads exceeded their budget",
            reports.len()
        );
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}
