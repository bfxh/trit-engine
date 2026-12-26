//! `tests` for `owned.rs`, split into its own file: same tests,
//! same module path, the production file stays readable.

use super::*;
use crate::Finding;

fn finding(kind: Kind, amount_mm: i64) -> Finding {
    Finding {
        kind,
        severity: kind.severity(),
        id: 1,
        other: None,
        amount_mm,
    }
}

#[test]
fn a_crossing_is_not_hidden_by_a_clean_end_state() {
    let mut report = Report::default();
    report.record(finding(Kind::Interpenetration, 30), &CheckConfig::default());
    report.record(finding(Kind::PassThrough, 340), &CheckConfig::default());
    report.record(
        finding(Kind::StaticPassThrough, 420),
        &CheckConfig::default(),
    );
    let verdict = verdict_for(7, &report, true);
    assert_eq!(
        verdict,
        GateVerdict::Crossed {
            crossings: 2,
            travel_mm: 420,
            zone: Some(7),
        }
    );
    assert_eq!(verdict.name(), "crossed");
    assert!(!verdict.is_ok(), "a crossing is never a passing tick");

    let mut gate = Gate::new(CheckConfig::default());
    assert!(gate.is_ok());
    gate.crossed += 1;
    assert!(!gate.is_ok());
}

#[test]
fn leaving_the_level_outranks_a_crossing() {
    let mut report = Report::default();
    report.record(finding(Kind::PassThrough, 340), &CheckConfig::default());
    report.record(finding(Kind::OutOfBounds, 12), &CheckConfig::default());
    assert_eq!(
        verdict_for(9, &report, true),
        GateVerdict::OutOfBounds {
            bodies: 1,
            zone: Some(9),
        }
    );
}
