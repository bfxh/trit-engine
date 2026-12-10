//! Prints the report format on **synthetic** data.
//!
//! This is a layout check, not a measurement. Real numbers only come from a
//! running frame loop with markers wired to the actual pipeline.

use trit_latency::{FrameTrace, PresentPolicy, TraceRing};

fn main() {
    let frame_ns = 8_333_333_u64; // 120 Hz
    let mut ring = TraceRing::new(600);
    for i in 0..600_u64 {
        let jitter = i * 7919 % 400_000;
        let input = i * frame_ns + jitter;
        let sim_start = input + 1_200_000;
        let sim_end = sim_start + 2_100_000;
        let submit_start = sim_end + 300_000;
        let submit_end = submit_start + 900_000;
        let present_start = submit_end + 1_100_000;
        let present_end = present_start + 6_900_000;
        let t = [
            input,
            sim_start,
            sim_end,
            submit_start,
            submit_end,
            present_start,
            present_end,
        ];
        ring.push(FrameTrace::new(i, t).expect("monotonic markers"));
    }

    println!("SYNTHETIC DATA — format demo only, this is not a measurement.\n");
    print!(
        "{}",
        ring.report()
            .render_text_with_policy(Some(PresentPolicy::LOW_LATENCY))
    );

    // Late latch: the sample is taken after the tick began (0.8 ms into it) and
    // before submit, so `input age` reads 0 and the lead is reported instead.
    let mut fresh = TraceRing::new(60);
    for i in 0..60_u64 {
        let sim_start = i * frame_ns;
        let input = sim_start + 800_000;
        let sim_end = sim_start + 2_100_000;
        let submit_start = sim_end + 300_000;
        let submit_end = submit_start + 900_000;
        let present_start = submit_end + 1_100_000;
        let present_end = present_start + 6_900_000;
        let t = [
            input,
            sim_start,
            sim_end,
            submit_start,
            submit_end,
            present_start,
            present_end,
        ];
        fresh.push(FrameTrace::new(i, t).expect("monotonic markers"));
    }
    print!(
        "\n{}",
        fresh
            .report()
            .render_text_with_policy(Some(PresentPolicy::LOW_LATENCY))
    );
}
