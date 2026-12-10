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

use trit_view_adapter::{evaluate_feel, Filter, Trace};

fn main() {
    println!(
        "{:<18} {:>10} {:>10} {:>10} {:>8} {:>9}",
        "filter", "settle", "overshoot", "tremor", "cut", "drift"
    );
    for tremor_px in [0.2_f32, 0.4, 0.8] {
        let trace = Trace::aim_flick(300.0, 250, 750, tremor_px);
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
    println!("\nsettle = ms from hand-stop until the pose stays within 0.5 deg of the target");
    println!("cut    = share of the raw tremor removed over the last 500 ms");
    println!("drift  = final pose error vs the target (residual tremor + any lag left over); read it against raw");
}
