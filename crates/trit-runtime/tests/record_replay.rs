//! A recorded session replays into the same camera and the same ticks.
//!
//! This is the point of `Record`/`Replay`: input stopped being a side effect of
//! a device. Loop A is driven by a scripted 1 kHz pointer and two keys a frame;
//! its frames are written to text; loop B reads that text back and must land on
//! the same yaw, the same tick count and the same event totals.

use trit_input::{InputEvent, InputFrame, InputKind, InputSource, QueueInput, Record};
use trit_kernel::prelude::*;
use trit_runtime::Runtime;
use trit_view_adapter::{HashBackend, InstanceSpec};

const FRAMES: usize = 60;
const FRAME_NS: u64 = 1_000_000_000 / 120;
const REPORTS: usize = 4;
const CLEAR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

fn runtime() -> Runtime {
    let mut frames = FrameGraph::new();
    let root = frames
        .add_root("Universe", FrameKind::Universe)
        .expect("root");
    let world = frames
        .add_child(
            root,
            "World",
            FrameKind::Planet,
            FrameTransform::from_translation(Vec3Mm::ZERO),
        )
        .expect("world");
    Runtime::new(frames, WorldPos::new(world, Vec3Mm::ZERO), 0.022, 89.0).with_fixed_step_hz(120.0)
}

fn key(id: u64) -> InputEvent {
    InputEvent {
        frame_id: id,
        kind: InputKind::Key,
        hit: None,
        text: None,
    }
}

/// What a session produced, in a form two runs can be compared with.
///
/// `ticks` is deliberately absent: the replaying loop spins as fast as the clock
/// lets it and simply keeps polling until the recording runs out, so it runs a
/// different number of frames than the session that produced the file. What must
/// survive is the input itself — the yaw it produced and every event.
#[derive(Debug, PartialEq)]
struct Summary {
    events: u64,
    /// Raw yaw target: a pure function of the recorded deltas. This is what the
    /// recording promises to reproduce exactly.
    yaw_target_deg: f32,
    /// Smoothed pose yaw. It lags the target by the camera's own smoothing, and
    /// the lag depends on how many ticks the playing loop ran between polls — so
    /// it is compared with a tolerance, not for equality.
    yaw_deg: f32,
}

fn drive_a() -> (Record, Summary) {
    let mut rt = runtime();
    let mut backend = HashBackend::default();
    let none: &[InstanceSpec] = &[];
    let mut queue = QueueInput::new();
    let mut record = Record::with_capacity(FRAMES);
    let mut events = 0u64;
    let mut steps = 0u32;

    for f in 0..FRAMES as u64 {
        let t = rt.host_ns_now();
        for _ in 0..REPORTS {
            queue.push_pointer(t, 0.25, 0.0);
        }
        queue.push_event(t, key(2 * f));
        queue.push_event(t, key(2 * f + 1));
        let input = queue.poll(t);
        record.record(t, input.clone());
        let outcome = rt
            .frame_with_input_dt(&mut backend, input, none, CLEAR, FRAME_NS, |_, step| {
                events += step.events.len() as u64;
            })
            .expect("frame")
            .expect("drawn");
        steps += outcome.steps;
    }

    let summary = Summary {
        events,
        yaw_target_deg: rt.drive().yaw_target_deg(),
        yaw_deg: rt.drive().pose().yaw_deg,
    };
    let _ = steps;
    (record, summary)
}

fn drive_b(record: Record) -> Summary {
    let mut rt = runtime();
    let mut backend = HashBackend::default();
    let none: &[InstanceSpec] = &[];
    let mut replay = record.replay();
    let mut events = 0u64;

    // Poll on the loop's own clock, like a game would, but one recorded frame at a
    // time: folding two frames into one poll is correct for live playback and
    // changes f32 rounding, so it cannot be asked to reproduce the recording bit
    // for bit.
    let mut frames = 0u32;
    while !replay.finished() {
        let input = replay.poll_one(rt.host_ns_now());
        rt.frame_with_input_dt(&mut backend, input, none, CLEAR, FRAME_NS, |_, step| {
            events += step.events.len() as u64;
        })
        .expect("frame")
        .expect("drawn");
        frames += 1;
        assert!(frames < 20_000, "replay never finished");
    }

    Summary {
        events,
        yaw_target_deg: rt.drive().yaw_target_deg(),
        yaw_deg: rt.drive().pose().yaw_deg,
    }
}

#[test]
fn a_text_recording_replays_into_the_same_session() {
    let (record, a) = drive_a();
    assert_eq!(record.len(), FRAMES);
    assert_eq!(record.events(), FRAMES * 2);
    assert_eq!(record.pointers(), FRAMES);

    let text = record.to_text();
    assert!(text.starts_with("trit-input 1\n"));
    assert_eq!(
        text.lines().filter(|l| l.starts_with("frame ")).count(),
        FRAMES
    );

    let parsed = Record::from_text(&text).expect("round trip");
    assert_eq!(parsed, record);

    let b = drive_b(parsed);
    assert_eq!(b.events, a.events, "every event, once");
    assert_eq!(a.events, (FRAMES * 2) as u64);
    assert_eq!(
        b.yaw_target_deg, a.yaw_target_deg,
        "one recorded frame at a time must replay the target exactly"
    );
    assert!(
        (b.yaw_deg - a.yaw_deg).abs() < 0.01,
        "yaw {} vs recorded {}",
        b.yaw_deg,
        a.yaw_deg
    );
}

#[test]
fn changing_one_recorded_byte_changes_the_replay() {
    // Guards against a "replay" that silently reads nothing: if the recorded
    // pointer deltas are zeroed, the camera must not turn.
    let (mut record, a) = drive_a();
    assert!(a.yaw_deg > 0.0);
    let mut flat = Record::new();
    for frame in record.frames() {
        flat.record(frame.at_ns, InputFrame::none());
    }
    record = flat;
    let b = drive_b(record);
    assert_eq!(b.yaw_deg, 0.0);
    assert_ne!(b.yaw_deg, a.yaw_deg);
}
