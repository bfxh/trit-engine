//! Sweeps pointer filters over one synthetic aim gesture.
//!
//! ```text
//! cargo run -p trit-view-adapter --example camera_feel_demo
//! ```
//!
//! Gesture: 300 px flick over 250 ms (hand overshoots 12% and comes back), then
//! 750 ms of holding with tremor of the given RMS. Metric columns are settling
//! time (within 0.5° for good), overshoot past the target, residual tremor, and
//! how much of the raw tremor the filter removed.
//!
//! `TRIT_INPUT_HZ` takes a comma list of pointer sample rates to sweep, e.g.
//! `TRIT_INPUT_HZ=1000,500,250,125,60`. The default is `1000`, which is the grid
//! the gesture was defined on. Lower rates are the same hand motion reported in
//! coarser steps, not a quieter hand.

use trit_view_adapter::{
    evaluate_feel, input_age_ms, tracking_lag_continuous_ms, tracking_lag_ms, CameraDrive, Filter,
    PointerSample, Trace, DEFAULT_SENSITIVITY_DEG_PER_PX,
};

fn main() {
    let rates: Vec<u32> = std::env::var("TRIT_INPUT_HZ")
        .unwrap_or_else(|_| "1000".to_string())
        .split(',')
        .filter_map(|part| part.trim().parse::<u32>().ok())
        .collect();
    for sample_hz in rates {
        // The trace grid is a divisor of 1 kHz, so 60 Hz really runs at 62.5 Hz.
        let probe = Trace::aim_flick_at(300.0, 250, 750, 0.4, sample_hz);
        println!(
            "\n=== pointer at {sample_hz} Hz requested ({:.1} Hz actual), frames at 120 Hz ===",
            probe.sample_hz()
        );
        let age = input_age_ms(&probe);
        println!(
            "    input age: mean {:.1} ms, p90 {:.1} ms (one period = {:.1} ms)",
            age.mean_ms,
            age.p90_ms,
            probe.sample_ns as f32 / 1e6
        );
        sweep(sample_hz);
    }
}

fn sweep(sample_hz: u32) {
    println!(
        "{:<18} {:>10} {:>10} {:>10} {:>8} {:>9}",
        "filter", "settle", "overshoot", "tremor", "cut", "drift"
    );
    for tremor_px in [0.2_f32, 0.4, 0.8] {
        let trace = Trace::aim_flick_at(300.0, 250, 750, tremor_px, sample_hz);
        println!(
            "\n-- hand tremor {:.1} px RMS, hand overshoot {:.2} deg --",
            tremor_px, trace.hand_overshoot_deg
        );
        let filters = [
            Filter::Raw,
            Filter::Ema { alpha: 0.7 },
            Filter::Ema { alpha: 0.5 },
            Filter::Ema { alpha: 0.3 },
            Filter::Ema { alpha: 0.15 },
            Filter::Ema { alpha: 0.08 },
        ];
        for filter in filters {
            let report = evaluate_feel(&trace, filter);
            println!("{}", report.row(&filter.name()));
        }
    }
    // Per-frame alpha, so this table does not depend on the pointer sample rate.
    println!("\n-- steady-state tracking lag at 120 Hz (target moving ~22 deg/s) --");
    for filter in [
        Filter::Raw,
        Filter::Ema { alpha: 0.7 },
        Filter::Ema { alpha: 0.5 },
        Filter::Ema { alpha: 0.3 },
        Filter::Ema { alpha: 0.15 },
        Filter::Ema { alpha: 0.08 },
    ] {
        println!("{:<18} {:>7.1} ms", filter.name(), tracking_lag_ms(filter));
    }
    println!("    lag = how far the shown pose trails a target moving at constant speed;");
    println!(
        "    a first-order filter pays (1 - alpha) / alpha frames, which settle time cannot see."
    );

    // The model above prices a filter that steps once per frame; the runtime steps
    // by dt, which is a different (slower) filter at the same alpha.
    println!("\n-- same ramp through the runtime path (CameraDrive::with_smoothing) --");
    println!(
        "{:<18} {:>10} {:>12} {:>10}",
        "filter", "per-frame", "continuous", "runtime"
    );
    for filter in [
        Filter::Raw,
        Filter::Ema { alpha: 0.7 },
        Filter::Ema { alpha: 0.5 },
        Filter::Ema { alpha: 0.3 },
        Filter::Ema { alpha: 0.15 },
    ] {
        let mut drive = CameraDrive::new(DEFAULT_SENSITIVITY_DEG_PER_PX, 89.0);
        drive = match filter {
            Filter::Raw => drive,
            Filter::Ema { alpha } => drive.with_smoothing(alpha),
        };
        for step in 1..=500 {
            drive.apply(PointerSample::new(step * 1_000_000, 1.0, 0.0));
        }
        let runtime_ms =
            (drive.yaw_target_deg() - drive.yaw_deg()) / DEFAULT_SENSITIVITY_DEG_PER_PX;
        println!(
            "{:<18} {:>7.1} ms {:>9.1} ms {:>7.1} ms",
            filter.name(),
            tracking_lag_ms(filter),
            tracking_lag_continuous_ms(filter),
            runtime_ms
        );
    }
    println!("    runtime = CameraDrive fed 1 px/ms samples at 1 kHz, measured the same way;");
    println!("    it matches the continuous column, not the per-frame one - budget that number.");

    println!("\nsettle = ms from hand-stop until the pose stays within 0.5 deg of the target");
    println!("cut    = share of the raw tremor removed over the last 500 ms");
    println!("drift  = final pose error vs the target (residual tremor + any lag left over); read it against raw");
}
