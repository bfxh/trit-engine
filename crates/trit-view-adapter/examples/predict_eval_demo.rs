//! Prints the predictor calibration table: residual after predicting, against
//! residual from holding the latched pose, for a set of scripted motions.
//!
//! ```text
//! cargo run -p trit-view-adapter --example predict_eval_demo
//! ```
//!
//! Read it as: `hold px` is the warp distance the guard band must cover today,
//! `predict px` is what is left after extrapolating a frame ahead, and `worse%`
//! is how often extrapolating made the warp distance larger than doing nothing.
//!
//! The second table sweeps the horizon, because "one frame" is a choice: the
//! longer the extrapolation, the more latency it can hide and the more the fit's
//! lag matters.

use trit_view_adapter::{
    default_motions, degrees_to_px, evaluate, EvalConfig, Motion, MotionReport, PredictionPolicy,
};

fn main() {
    let config = EvalConfig::DEFAULT;
    let policy = PredictionPolicy::DEFAULT;
    println!(
        "samples {} us, frames {} us, horizon {} us, {} frames per trace\n",
        config.sample_period_ns / 1_000,
        config.frame_period_ns / 1_000,
        config.horizon_ns / 1_000,
        config.frames
    );
    println!(
        "{:<34} {:>9} {:>9} {:>9} {:>9} {:>7} {:>7}",
        "motion", "hold rms", "pred rms", "hold px", "pred px", "gain", "worse"
    );
    println!("{}", "-".repeat(92));

    for motion in default_motions() {
        let report = evaluate(motion, policy, config);
        print_row(&report);
    }

    let focal_px = (1080.0_f64 / 2.0) / (30.0_f64).to_radians().tan();
    println!(
        "\nreference lens: f = {focal_px:.1} px, 1080 px tall, 60 deg vertical FOV \
         -> 1 deg near the centre is about {:.1} px",
        degrees_to_px(1.0)
    );

    println!("\nRMS improvement (%) by horizon, one frame = 8.33 ms:");
    let horizons_ms = [4.17_f32, 8.33, 16.7, 33.3];
    print!("{:<34}", "motion");
    for ms in horizons_ms {
        print!("{:>10}", format!("{ms:.1} ms"));
    }
    println!();
    println!("{}", "-".repeat(74));

    let sweeps = [
        Motion::Constant { rate_deg_s: 90.0 },
        Motion::Sine {
            freq_hz: 2.0,
            amp_deg: 10.0,
        },
        Motion::Stop {
            rate_deg_s: 400.0,
            at_ns: 500_000_000,
        },
        Motion::Jitter {
            rate_deg_s: 60.0,
            jitter_deg: 0.5,
        },
    ];
    for motion in sweeps {
        print!("{:<34}", motion.name());
        for ms in horizons_ms {
            let horizon = (ms as f64 * 1e6) as u64;
            let report = evaluate(
                motion,
                policy,
                EvalConfig {
                    horizon_ns: horizon,
                    ..config
                },
            );
            print!("{:>9.0}%", report.rms_improvement_pct());
        }
        println!();
    }
    println!(
        "\ngain is RMS(predicted) vs RMS(held) to present time; negative would mean \
         prediction made the warp distance worse"
    );
}

fn print_row(report: &MotionReport) {
    println!(
        "{:<34} {:>8.3}d {:>8.3}d {:>8.1} {:>8.1} {:>6.0}% {:>6.1}%",
        report.name,
        report.hold.rms_deg,
        report.predict.rms_deg,
        report.hold.rms_px,
        report.predict.rms_px,
        report.rms_improvement_pct(),
        report.worse_frac() * 100.0,
    );
}
