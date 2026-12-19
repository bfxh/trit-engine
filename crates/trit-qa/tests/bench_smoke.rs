//! Smoke tests for the benchmark helpers and the budget contract.
//!
//! The real workloads run in `examples/quality_bench.rs` (release build). Here
//! a tiny iteration scale keeps the suite fast while still exercising every
//! workload once, and [`BenchReport`] fields/formatting/budget logic are
//! checked exactly.

use std::time::Duration;

use trit_qa::bench::{run_benchmarks, BenchReport, WORKLOADS};

#[test]
fn workload_names_and_order_are_stable() {
    let names: Vec<&str> = WORKLOADS.iter().map(|spec| spec.name).collect();
    assert_eq!(
        names,
        vec![
            "scene_roundtrip",
            "anim_sample",
            "runtime_step",
            "runtime_checkpoint",
            "cook_manifest_roundtrip",
            "asset_json_import",
            "netcode_delta",
            "reliable_udp_loss",
        ],
        "benchmark names are part of the bench output contract"
    );
    let mut unique = names.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), names.len(), "workload names must be unique");

    for spec in WORKLOADS {
        assert!(spec.base_iters >= 1, "{}", spec.name);
        assert!(spec.base_budget_ms.is_finite(), "{}", spec.name);
        // Budgets are deliberately wide catastrophic-regression guards.
        assert!(
            spec.base_budget_ms >= 1_000.0,
            "{}: budget {} ms is too tight to survive CI jitter",
            spec.name,
            spec.base_budget_ms
        );
    }

    // Base iteration counts documented in docs/QUALITY.md.
    let iters: Vec<u64> = WORKLOADS.iter().map(|spec| spec.base_iters).collect();
    assert_eq!(iters, vec![8, 10_000, 5_000, 100, 1_000, 1_000, 200, 100]);
    let budgets: Vec<f64> = WORKLOADS.iter().map(|spec| spec.base_budget_ms).collect();
    assert_eq!(
        budgets,
        vec![10_000.0, 10_000.0, 10_000.0, 10_000.0, 15_000.0, 5_000.0, 10_000.0, 10_000.0]
    );
}

#[test]
fn bench_report_line_format_and_budget_evaluation() {
    let within = BenchReport {
        name: "scene_roundtrip",
        iters: 8,
        elapsed: Duration::from_millis(10),
        budget_ms: 20.0,
    };
    assert_eq!(within.elapsed_ms(), 10.0);
    assert_eq!(within.ns_per_op(), 1_250_000.0);
    assert!(within.within_budget());
    let line = within.to_line();
    assert_eq!(
        line,
        "bench name=scene_roundtrip iters=8 elapsed_ms=10.000 ns_per_op=1250000.0 budget_ms=20.0 within_budget=true"
    );
    let keys: Vec<&str> = line
        .split(' ')
        .skip(1)
        .map(|field| field.split('=').next().unwrap())
        .collect();
    assert_eq!(
        keys,
        vec![
            "name",
            "iters",
            "elapsed_ms",
            "ns_per_op",
            "budget_ms",
            "within_budget"
        ]
    );

    let over = BenchReport {
        name: "runtime_step",
        iters: 5_000,
        elapsed: Duration::from_millis(25),
        budget_ms: 20.0,
    };
    assert!(!over.within_budget());
    assert!(over.to_line().ends_with("within_budget=false"));
    assert!(over.to_line().contains("name=runtime_step iters=5000 "));

    // Exactly at the budget counts as within budget.
    let boundary = BenchReport {
        name: "anim_sample",
        iters: 1,
        elapsed: Duration::from_millis(20),
        budget_ms: 20.0,
    };
    assert!(boundary.within_budget());

    // Zero iterations never divides by zero.
    let zero = BenchReport {
        name: "anim_sample",
        iters: 0,
        elapsed: Duration::from_millis(1),
        budget_ms: 1.0,
    };
    assert_eq!(zero.ns_per_op(), 0.0);
    assert!(zero.within_budget());
}

#[test]
fn run_benchmarks_smoke_is_deterministic_and_within_budget() {
    let reports = run_benchmarks(0.004, 1000.0);
    assert_eq!(reports.len(), WORKLOADS.len());
    for (report, spec) in reports.iter().zip(WORKLOADS.iter()) {
        assert_eq!(report.name, spec.name);
        assert!(report.iters >= 1);
        assert!(report.iters <= spec.base_iters);
        assert_eq!(report.budget_ms, spec.base_budget_ms * 1000.0);
        assert!(
            report.within_budget(),
            "{}: {} ms exceeds {} ms",
            report.name,
            report.elapsed_ms(),
            report.budget_ms
        );
        let line = report.to_line();
        assert!(
            line.starts_with(&format!(
                "bench name={} iters={} ",
                report.name, report.iters
            )),
            "unexpected line: {line}"
        );
        assert!(
            line.ends_with("within_budget=true"),
            "unexpected line: {line}"
        );
        assert_eq!(line.split(' ').count(), 7, "unexpected line: {line}");
        assert!(report.elapsed > Duration::ZERO);
        assert!(report.ns_per_op() > 0.0);
    }

    // Names, order and iteration counts are deterministic across runs; only
    // timings vary.
    let again = run_benchmarks(0.004, 1000.0);
    let first_names: Vec<&str> = reports.iter().map(|report| report.name).collect();
    let second_names: Vec<&str> = again.iter().map(|report| report.name).collect();
    assert_eq!(first_names, second_names);
    let first_iters: Vec<u64> = reports.iter().map(|report| report.iters).collect();
    let second_iters: Vec<u64> = again.iter().map(|report| report.iters).collect();
    assert_eq!(first_iters, second_iters);

    // A tiny iteration scale clamps every workload to at least one iteration.
    let tiny = run_benchmarks(0.000_001, 1000.0);
    assert!(tiny.iter().all(|report| report.iters == 1), "{tiny:?}");

    // Non-finite or non-positive budget scales fall back to 1.0 (base budget).
    let fallback = run_benchmarks(0.004, -5.0);
    for (report, spec) in fallback.iter().zip(WORKLOADS.iter()) {
        assert_eq!(report.budget_ms, spec.base_budget_ms);
    }

    // Budget scaling multiplies every budget.
    let scaled = run_benchmarks(0.004, 2.5);
    for (report, spec) in scaled.iter().zip(WORKLOADS.iter()) {
        assert_eq!(report.budget_ms, spec.base_budget_ms * 2.5);
    }
}
