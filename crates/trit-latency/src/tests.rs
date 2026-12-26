//! `tests` for `lib.rs`, split into its own file: same tests,
//! same module path, the production file stays readable.

use super::*;

fn trace(frame_id: u64, t: [Ns; MARKER_COUNT]) -> FrameTrace {
    FrameTrace::new(frame_id, t).expect("monotonic markers")
}

#[test]
fn stages_sum_to_end_to_end() {
    let frame = trace(1, [0, 100, 400, 450, 500, 900, 1000]);
    assert_eq!(frame.stage(Stage::InputAge), 100);
    assert_eq!(frame.stage(Stage::Sim), 300);
    assert_eq!(frame.stage(Stage::Prepare), 50);
    assert_eq!(frame.stage(Stage::Submit), 50);
    assert_eq!(frame.stage(Stage::Queue), 400);
    assert_eq!(frame.stage(Stage::Present), 100);
    let sum: Ns = Stage::ALL.into_iter().map(|s| frame.stage(s)).sum();
    assert_eq!(sum, frame.end_to_end());
}

#[test]
fn latch_age_covers_stale_samples_and_late_latch_leads() {
    // Stale sample: it predates the tick and is already old at submit.
    let frame = trace(1, [900, 1_000, 1_500, 1_800, 2_000, 2_000, 3_000]);
    assert_eq!(frame.stage(Stage::InputAge), 100);
    assert_eq!(frame.latch_age(), 900);

    // Late latch: the sample arrives after the tick started, so `input age`
    // reads zero by design, but submit still pays the lead.
    let frame = trace(2, [1_200, 1_000, 1_500, 1_800, 2_000, 2_000, 3_000]);
    assert_eq!(frame.stage(Stage::InputAge), 0);
    assert_eq!(frame.input_lead(), Some(200));
    assert_eq!(frame.latch_age(), 600);
}

#[test]
fn out_of_order_marker_is_rejected() {
    let error = FrameTrace::new(1, [0, 100, 400, 350, 500, 900, 1000]).unwrap_err();
    assert_eq!(
        error,
        TraceError::OutOfOrder {
            later: Marker::SubmitStart,
            earlier: Marker::SimEnd,
        }
    );
}

#[test]
fn percentiles_use_nearest_rank() {
    let stats = Percentiles::from_samples(&[4, 1, 3, 2]).unwrap();
    assert_eq!(stats.count, 4);
    assert_eq!(stats.min, 1);
    assert_eq!(stats.p50, 2);
    assert_eq!(stats.p90, 4);
    assert_eq!(stats.p99, 4);
    assert_eq!(stats.max, 4);
    assert!(Percentiles::from_samples(&[]).is_none());
}

#[test]
fn ring_keeps_the_newest_frames() {
    let mut ring = TraceRing::new(3);
    for id in 0..5 {
        ring.push(trace(id, [0, 1, 2, 3, 4, 5, 6]));
    }
    assert_eq!(ring.len(), 3);
    assert_eq!(ring.iter().next().map(FrameTrace::frame_id), Some(2));
    assert_eq!(ring.report().frames, 3);
}

#[test]
fn report_renders_all_stages_and_csv_rows() {
    let mut ring = TraceRing::new(8);
    ring.push(trace(
        0,
        [
            0, 1_000_000, 2_000_000, 3_000_000, 4_000_000, 5_000_000, 6_000_000,
        ],
    ));
    let report = ring.report();

    let text = report.render_text();
    assert!(text.contains("input age"));
    assert!(text.contains("queue"));
    assert!(text.contains("end to end"));

    let csv = report.render_csv();
    assert_eq!(csv.lines().count(), 1 + Stage::ALL.len() + 1);
    assert!(csv.starts_with("stage,frames,p50_ms,p90_ms,p99_ms,max_ms\n"));
    assert!(csv.contains("end_to_end,1,6.00"));
}

#[test]
fn present_policy_flags_extra_frames() {
    assert!(PresentPolicy::default().is_low_latency());
    assert_eq!(PresentPolicy::default().added_frames(), 0);
    assert_eq!(PresentPolicy::default().validate(), Ok(()));

    let deep = PresentPolicy {
        queue_depth: 3,
        vsync: true,
        late_latch: false,
    };
    assert!(!deep.is_low_latency());
    assert_eq!(deep.added_frames(), 3);
    assert_eq!(deep.validate(), Ok(()));

    let zero = PresentPolicy {
        queue_depth: 0,
        ..PresentPolicy::LOW_LATENCY
    };
    assert_eq!(zero.validate(), Err(PolicyError::ZeroQueueDepth));
}

#[test]
fn report_warns_when_policy_is_not_low_latency() {
    let mut ring = TraceRing::new(4);
    ring.push(trace(0, [0, 1, 2, 3, 4, 5, 6]));
    let report = ring.report();

    let quiet = report.render_text_with_policy(Some(PresentPolicy::LOW_LATENCY));
    assert!(quiet.contains("queue depth 1"));
    assert!(!quiet.contains("warning:"));

    let loud = report.render_text_with_policy(Some(PresentPolicy {
        queue_depth: 2,
        ..PresentPolicy::LOW_LATENCY
    }));
    assert!(loud.contains("warning:"));
}

#[test]
fn clock_builds_a_trace_from_offsets() {
    let mut clock = FrameClock::new();
    clock.frame(7);
    for (marker, offset_ms) in [
        (Marker::Input, 0),
        (Marker::SimStart, 2),
        (Marker::SimEnd, 4),
        (Marker::SubmitStart, 5),
        (Marker::SubmitEnd, 6),
        (Marker::PresentStart, 7),
        (Marker::PresentEnd, 14),
    ] {
        clock.mark_after(marker, Duration::from_millis(offset_ms));
    }
    let frame = clock.finish().unwrap();
    assert_eq!(frame.frame_id(), 7);
    assert_eq!(frame.end_to_end(), 14_000_000);
    assert_eq!(frame.stage(Stage::Queue), 1_000_000);
}

#[test]
fn clock_reports_missing_markers() {
    let mut clock = FrameClock::new();
    clock.frame(1);
    clock.mark_after(Marker::Input, Duration::from_millis(1));
    assert_eq!(
        clock.finish().unwrap_err(),
        TraceError::Missing(Marker::SimStart)
    );
}

fn aligned_clock(anchor_ns: Ns) -> (FrameClock, Instant) {
    let t0 = Instant::now();
    let mut clock = FrameClock::with_time_base(TimeBase::new(t0, anchor_ns));
    clock.begin_frame(1, t0, anchor_ns);
    (clock, t0)
}

fn mark_pipeline(clock: &mut FrameClock, t0: Instant) {
    for (marker, ms) in [
        (Marker::SimStart, 2),
        (Marker::SimEnd, 6),
        (Marker::SubmitStart, 7),
        (Marker::SubmitEnd, 8),
        (Marker::PresentStart, 9),
        (Marker::PresentEnd, 16),
    ] {
        clock.mark_at(marker, t0 + Duration::from_millis(ms));
    }
}

#[test]
fn time_base_translates_both_directions() {
    let anchor = Instant::now();
    let base = TimeBase::new(anchor, 1_000);
    assert_eq!(base.host_ns(anchor), 1_000);
    assert_eq!(base.host_ns(anchor + Duration::from_micros(3)), 4_000);
    // Before the anchor it saturates instead of wrapping.
    assert_eq!(base.host_ns(anchor - Duration::from_micros(2)), 0);
}

#[test]
fn input_marker_keeps_the_sample_timestamp() {
    let (mut clock, t0) = aligned_clock(10_000_000_000);
    // The sample was taken 4 ms before the frame began.
    clock.mark_sample(Marker::Input, 9_996_000_000);
    mark_pipeline(&mut clock, t0);

    let frame = clock.finish().unwrap();
    assert_eq!(frame.at(Marker::Input), 9_996_000_000);
    assert_eq!(frame.stage(Stage::InputAge), 6_000_000);
    assert_eq!(frame.end_to_end(), 20_000_000);
    assert_eq!(frame.input_lead(), None);
}

#[test]
fn sample_after_tick_start_is_a_late_latch_lead() {
    let (mut clock, t0) = aligned_clock(10_000_000_000);
    clock.mark_sample(Marker::Input, 10_003_000_000);
    mark_pipeline(&mut clock, t0);

    let frame = clock.finish().unwrap();
    assert_eq!(frame.stage(Stage::InputAge), 0);
    assert_eq!(frame.input_lead(), Some(1_000_000));
    assert_eq!(frame.end_to_end(), 13_000_000);

    // The stages overlap the lead, so they sum to end-to-end plus the lead.
    let sum: Ns = Stage::ALL.into_iter().map(|s| frame.stage(s)).sum();
    assert_eq!(sum, frame.end_to_end() + 1_000_000);
}

#[test]
fn sample_after_submit_start_is_rejected() {
    let (mut clock, t0) = aligned_clock(10_000_000_000);
    clock.mark_sample(Marker::Input, 10_008_000_000);
    mark_pipeline(&mut clock, t0);

    assert_eq!(
        clock.finish().unwrap_err(),
        TraceError::SampleAfterSubmit {
            input: 10_008_000_000,
            submit: 10_007_000_000,
        }
    );
}

#[test]
fn frame_without_a_new_sample_starts_at_the_anchor() {
    let (mut clock, t0) = aligned_clock(4_000_000_000);
    for (marker, ms) in [
        (Marker::SimStart, 0),
        (Marker::SimEnd, 3),
        (Marker::SubmitStart, 4),
        (Marker::SubmitEnd, 5),
        (Marker::PresentStart, 6),
        (Marker::PresentEnd, 11),
    ] {
        clock.mark_at(marker, t0 + Duration::from_millis(ms));
    }

    let frame = clock.finish().unwrap();
    assert_eq!(frame.at(Marker::Input), 4_000_000_000);
    assert_eq!(frame.stage(Stage::InputAge), 0);
    assert_eq!(frame.end_to_end(), 11_000_000);
}

#[test]
fn report_counts_late_latch_frames() {
    let mut ring = TraceRing::new(4);
    ring.push(trace(0, [0, 0, 4, 5, 6, 7, 14]));
    // Sample at 2 arrives after the tick started at 0, before submit at 5.
    ring.push(trace(1, [2, 0, 4, 5, 6, 7, 14]));

    let report = ring.report();
    assert_eq!(report.late_latch_frames, 1);
    assert!(report.render_text().contains("late latch: 1/2"));
}
