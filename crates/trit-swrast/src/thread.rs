//! A render thread in front of a [`ViewBackend`]: the game loop hands a frame
//! over and keeps running while the backend draws it.
//!
//! M1.40 put a real rasterizer into the loop and the loop's own cost vanished
//! under it: `present` became 8.42 ms at 960×540, larger than the 8.33 ms frame
//! budget. That is not a rasterizer problem, it is a threading problem — a real
//! engine does not rasterize on the thread that reads the mouse.
//!
//! The policy here is the simplest one that can be defended:
//!
//! - **One pending frame.** A new handoff replaces the one still waiting; the
//!   replaced frame is counted, not rendered. Rendering a frame the display will
//!   never show is pure latency, not smoothness.
//! - **One result slot.** If the loop does not collect a finished frame before
//!   the next one lands, the older one is dropped and counted (`stale`). Pixels
//!   that nobody took cannot be shown.
//! - **No back-pressure on the loop.** `submit` never blocks on the worker; it
//!   takes a lock, swaps an `Option`, signals a condvar and returns. That is the
//!   whole point: [`RenderThread`] implements [`ViewBackend`], so the loop code
//!   is unchanged and only the backend is swapped.
//!
//! What it costs: the pixels of frame *n* become available up to one render
//! period after the loop handed frame *n* over. `docs/LATENCY.md` §5.19 measures
//! that trade instead of assuming it is free.

use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use trit_view_adapter::{FrameOutput, SceneFrame, ViewBackend, ViewError};

/// Backends that can hand back the framebuffer they just drew.
///
/// Kept as a local trait: the view contract deliberately says nothing about
/// pixels (a GPU backend resolves them into a swapchain image, not a `Vec`), so
/// this is the render-thread's own requirement, not an extension of the contract.
pub trait FrameSink: ViewBackend + Send + 'static {
    /// Framebuffer size in pixels.
    fn size(&self) -> (u32, u32);

    /// RGBA8 copy of the last submitted frame, if this backend keeps pixels.
    fn copy_pixels(&self) -> Option<Vec<u8>> {
        None
    }

    /// Out-of-band world anchor for the next submit (see [`Swrast::set_world_anchor`]).
    ///
    /// The view contract is camera-relative, so a backend that needs the camera's
    /// world transform has to be told. On a render thread that transform must
    /// travel *with* the frame, not be read later from a shared cell — otherwise
    /// frame *n* gets frame *n+k*'s anchor.
    fn set_anchor(&mut self, anchor_m: [f32; 3]) {
        let _ = anchor_m;
    }
}

/// What happened to a handoff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handoff {
    /// Nothing was waiting; the worker will pick this frame up.
    Queued,
    /// A frame was still waiting and was dropped in favour of this one.
    Replaced { dropped_frame_id: u64 },
    /// The thread is shutting down; nothing will be drawn.
    Closed,
}

/// One finished frame, as collected by the loop.
#[derive(Clone, Debug)]
pub struct RenderedFrame {
    /// What the backend returned: frame id, size, pixel hash, hits.
    pub output: FrameOutput,
    /// Monotonic nanoseconds at the moment the loop handed the frame over.
    pub captured_ns: u64,
    /// Monotonic nanoseconds when the worker finished it.
    pub finished_ns: u64,
    /// Time the backend spent inside `submit`.
    pub render_ns: u64,
    /// RGBA8 copy of the framebuffer, if the backend keeps pixels.
    pub pixels: Option<Vec<u8>>,
}

impl RenderedFrame {
    /// How old the pixels were when the loop collected them.
    ///
    /// This is the number the render thread is judged by: for the synchronous
    /// path it is the render time itself, for this path it is queue + render.
    pub fn age_ns(&self, now_ns: u64) -> u64 {
        now_ns.saturating_sub(self.captured_ns)
    }
}

/// Counters, for reporting and tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ThreadStats {
    /// Frames the worker finished.
    pub rendered: u64,
    /// Frames replaced in the pending slot before the worker took them.
    pub dropped: u64,
    /// Finished frames the loop never collected before a newer one arrived.
    pub stale: u64,
    /// Frames the backend refused (validation or backend error).
    pub errors: u64,
}

struct State {
    anchor: [f32; 3],
    pending: Option<Job>,
    latest: Option<RenderedFrame>,
    stats: ThreadStats,
    last_error: Option<String>,
    closed: bool,
}

struct Job {
    frame: SceneFrame,
    captured_ns: u64,
    anchor_m: [f32; 3],
}

struct Shared {
    state: Mutex<State>,
    signal: Condvar,
}

/// A monotonic clock shared by both threads, in nanoseconds.
///
/// `Instant` is not convertible to an integer, and the latency markers already
/// use a nanosecond domain, so the thread stamps handoffs against one process
/// origin.
pub fn now_ns() -> u64 {
    static ORIGIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let origin = ORIGIN.get_or_init(Instant::now);
    origin.elapsed().as_nanos().min(u64::MAX as u128) as u64
}

/// A `ViewBackend` that draws on its own thread.
///
/// Drop it and the worker stops after the frame it is drawing; call
/// [`RenderThread::shutdown`] to join deterministically.
pub struct RenderThread {
    shared: Arc<Shared>,
    handle: Option<JoinHandle<()>>,
    width: u32,
    height: u32,
}

impl RenderThread {
    /// Move `backend` onto a worker thread.
    pub fn spawn<B: FrameSink>(backend: B) -> Self {
        Self::spawn_with_setup(backend, || {})
    }

    /// Same, but runs `setup` as the first thing on the new thread.
    ///
    /// This is the hook for thread-local policy that cannot cross a thread
    /// boundary any other way. Thread priority is the case that motivated it: a
    /// thread has to raise its own priority, and `std` hands out no thread handle
    /// through which anyone else could do it. Whatever `setup` computes is
    /// dropped, so a refusal has to be recorded (or printed) by the closure
    /// itself — see `examples/thread_priority_demo.rs`.
    pub fn spawn_with_setup<B: FrameSink, F: FnOnce() + Send + 'static>(
        backend: B,
        setup: F,
    ) -> Self {
        let (width, height) = backend.size();
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                anchor: [0.0; 3],
                pending: None,
                latest: None,
                stats: ThreadStats::default(),
                last_error: None,
                closed: false,
            }),
            signal: Condvar::new(),
        });
        let worker = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("trit-render".to_string())
            .spawn(move || {
                setup();
                run(backend, worker)
            })
            .expect("spawn render thread");
        Self {
            shared,
            handle: Some(handle),
            width,
            height,
        }
    }

    /// Hand a frame over. Never waits for the worker.
    ///
    /// `captured_ns` is stamped here rather than by the caller so the age of the
    /// pixels is measured from the handoff, not from whenever the caller got
    /// around to building the frame.
    pub fn submit_frame(&self, frame: SceneFrame) -> Handoff {
        self.submit_frame_at(frame, now_ns())
    }

    /// Same, with an explicit timestamp (tests and callers that already hold one).
    pub fn submit_frame_at(&self, frame: SceneFrame, captured_ns: u64) -> Handoff {
        let mut state = self.shared.state.lock().expect("render state");
        if state.closed {
            return Handoff::Closed;
        }
        let anchor_m = state.anchor;
        let replaced = state.pending.replace(Job {
            frame,
            captured_ns,
            anchor_m,
        });
        let outcome = match replaced {
            Some(job) => {
                state.stats.dropped += 1;
                Handoff::Replaced {
                    dropped_frame_id: job.frame.frame_id,
                }
            }
            None => Handoff::Queued,
        };
        drop(state);
        self.shared.signal.notify_one();
        outcome
    }

    /// Where the camera stood in world space when the frame was built.
    ///
    /// Copied into each handoff under the same lock, so a frame is always drawn
    /// with the anchor that belonged to it.
    pub fn set_world_anchor(&self, anchor_m: [f32; 3]) {
        self.shared.state.lock().expect("render state").anchor = anchor_m;
    }

    /// Take the newest finished frame, if there is one. Never blocks.
    pub fn try_take(&self) -> Option<RenderedFrame> {
        self.shared
            .state
            .lock()
            .expect("render state")
            .latest
            .take()
    }

    /// Wait up to `timeout` for a finished frame.
    pub fn take_timeout(&self, timeout: Duration) -> Option<RenderedFrame> {
        let deadline = Instant::now() + timeout;
        let mut state = self.shared.state.lock().expect("render state");
        loop {
            if let Some(frame) = state.latest.take() {
                return Some(frame);
            }
            if state.closed {
                return None;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            let (next, _) = self
                .shared
                .signal
                .wait_timeout(state, left)
                .expect("render state");
            state = next;
        }
    }

    /// Counters so far.
    pub fn stats(&self) -> ThreadStats {
        self.shared.state.lock().expect("render state").stats
    }

    /// Frames handed over but not yet taken.
    pub fn pending(&self) -> usize {
        usize::from(
            self.shared
                .state
                .lock()
                .expect("render state")
                .pending
                .is_some(),
        )
    }

    /// First backend error, if any. The loop keeps running; the pixels stop.
    pub fn error(&self) -> Option<String> {
        self.shared
            .state
            .lock()
            .expect("render state")
            .last_error
            .clone()
    }

    /// Stop the worker and wait for it. Any frame still pending is drawn first.
    pub fn shutdown(&mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        {
            let mut state = self.shared.state.lock().expect("render state");
            state.closed = true;
        }
        self.shared.signal.notify_all();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl ViewBackend for RenderThread {
    /// Hands the frame over and returns immediately.
    ///
    /// `pixels_hash` is `0` in the returned [`FrameOutput`]: the frame has not
    /// been drawn yet, so there is no hash to report. The real hash arrives with
    /// the [`RenderedFrame`] from [`RenderThread::try_take`]. Returned ids and
    /// sizes are real; `hits` is empty because hit testing happens after the
    /// frame exists.
    fn submit(&mut self, frame: &SceneFrame) -> Result<FrameOutput, ViewError> {
        frame.validate()?;
        let output = FrameOutput {
            frame_id: frame.frame_id,
            width: self.width,
            height: self.height,
            pixels_hash: 0,
            hits: Vec::new(),
        };
        self.submit_frame(frame.clone());
        Ok(output)
    }
}

impl Drop for RenderThread {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run<B: FrameSink>(mut backend: B, shared: Arc<Shared>) {
    loop {
        let job = {
            let mut state = shared.state.lock().expect("render state");
            while state.pending.is_none() && !state.closed {
                state = shared.signal.wait(state).expect("render state");
            }
            match state.pending.take() {
                Some(job) => job,
                // Closed with nothing left to draw.
                None => return,
            }
        };

        let started = Instant::now();
        backend.set_anchor(job.anchor_m);
        let result = backend.submit(&job.frame);
        let render_ns = started.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        let pixels = backend.copy_pixels();
        let finished_ns = now_ns();

        let mut state = shared.state.lock().expect("render state");
        match result {
            Ok(output) => {
                if state.latest.is_some() {
                    state.stats.stale += 1;
                }
                state.latest = Some(RenderedFrame {
                    output,
                    captured_ns: job.captured_ns,
                    finished_ns,
                    render_ns,
                    pixels,
                });
                state.stats.rendered += 1;
            }
            Err(error) => {
                state.stats.errors += 1;
                state.last_error = Some(error.to_string());
            }
        }
        drop(state);
        shared.signal.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use trit_kernel::prelude::*;
    use trit_view_adapter::{CameraPose, InstanceSpec, ViewAdapter};

    const W: u32 = 64;
    const H: u32 = 48;

    /// A backend with a controllable cost and no pixels: enough to test the
    /// handoff policy without depending on the rasterizer.
    struct Fake {
        delay: Duration,
        calls: u64,
    }

    impl Fake {
        fn new(delay_ms: u64) -> Self {
            Self {
                delay: Duration::from_millis(delay_ms),
                calls: 0,
            }
        }
    }

    impl ViewBackend for Fake {
        fn submit(&mut self, frame: &SceneFrame) -> Result<FrameOutput, ViewError> {
            if !self.delay.is_zero() {
                thread::sleep(self.delay);
            }
            self.calls += 1;
            Ok(FrameOutput {
                frame_id: frame.frame_id,
                width: W,
                height: H,
                pixels_hash: frame.frame_id.wrapping_mul(0x9E37_79B9_7F4A_7C15),
                hits: Vec::new(),
            })
        }
    }

    impl FrameSink for Fake {
        fn size(&self) -> (u32, u32) {
            (W, H)
        }
    }

    #[test]
    fn the_anchor_travels_with_the_frame() {
        // A backend that folds the anchor into its hash: if the worker read a
        // shared cell instead of the job, a later anchor would change an earlier
        // frame's hash.
        struct AnchorHash {
            anchor: [f32; 3],
        }

        impl ViewBackend for AnchorHash {
            fn submit(&mut self, frame: &SceneFrame) -> Result<FrameOutput, ViewError> {
                let bits = (self.anchor[0] * 1000.0) as u64;
                Ok(FrameOutput {
                    frame_id: frame.frame_id,
                    width: 1,
                    height: 1,
                    pixels_hash: bits,
                    hits: Vec::new(),
                })
            }
        }

        impl FrameSink for AnchorHash {
            fn size(&self) -> (u32, u32) {
                (1, 1)
            }

            fn set_anchor(&mut self, anchor_m: [f32; 3]) {
                self.anchor = anchor_m;
            }
        }

        let (mut adapter, landing) = setup();
        let mut thread = RenderThread::spawn(AnchorHash { anchor: [0.0; 3] });
        thread.set_world_anchor([1.0, 0.0, 0.0]);
        thread.submit_frame(frame(&mut adapter, landing, 1));
        // The loop moved on before the worker drew anything. If the anchor were
        // read from the shared cell at draw time, frame 1 would hash 2000.
        thread.set_world_anchor([2.0, 0.0, 0.0]);
        let drawn = thread
            .take_timeout(Duration::from_secs(2))
            .expect("frame 1");
        assert_eq!(drawn.output.frame_id, 1);
        assert_eq!(drawn.output.pixels_hash, 1000);
        thread.shutdown();
    }

    #[test]
    fn setup_runs_on_the_worker_before_the_first_frame() {
        use std::sync::atomic::{AtomicBool, Ordering};

        static SETUP_RAN: AtomicBool = AtomicBool::new(false);

        struct Probe;

        impl ViewBackend for Probe {
            fn submit(&mut self, frame: &SceneFrame) -> Result<FrameOutput, ViewError> {
                assert!(
                    SETUP_RAN.load(Ordering::SeqCst),
                    "the worker drew before its setup ran"
                );
                Ok(FrameOutput {
                    frame_id: frame.frame_id,
                    width: W,
                    height: H,
                    pixels_hash: 0,
                    hits: Vec::new(),
                })
            }
        }

        impl FrameSink for Probe {
            fn size(&self) -> (u32, u32) {
                (W, H)
            }
        }

        // The hook exists because thread-local policy (priority) cannot be set
        // from outside; so the test pins both halves: it runs on the worker, and
        // it runs before the worker's first draw.
        let (sender, receiver) = std::sync::mpsc::channel();
        let caller = std::thread::current().id();
        let mut render = RenderThread::spawn_with_setup(Probe, move || {
            SETUP_RAN.store(true, Ordering::SeqCst);
            let _ = sender.send(std::thread::current().id());
        });
        let (mut adapter, landing) = setup();
        render.submit_frame(frame(&mut adapter, landing, 1));
        let drawn = render
            .take_timeout(Duration::from_secs(2))
            .expect("frame 1");
        assert_eq!(drawn.output.frame_id, 1);
        let worker = receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("worker id");
        assert_ne!(worker, caller, "setup ran on the calling thread");
        render.shutdown();
    }

    fn setup() -> (ViewAdapter, FrameId) {
        let mut frames = FrameGraph::new();
        let universe = frames
            .add_root("Universe", FrameKind::Universe)
            .expect("root");
        let terra = frames
            .add_child(
                universe,
                "Terra",
                FrameKind::Planet,
                FrameTransform::from_translation(Vec3Mm::ZERO),
            )
            .expect("terra");
        let landing = frames
            .add_child(
                terra,
                "Terra.Landing",
                FrameKind::LandingZone,
                FrameTransform::from_translation(Vec3Mm::ZERO),
            )
            .expect("landing");
        (ViewAdapter::new(frames), landing)
    }

    fn frame(adapter: &mut ViewAdapter, landing: FrameId, frame_id: u64) -> SceneFrame {
        let instance = InstanceSpec {
            id: 1,
            asset: 100,
            position: WorldPos::new(landing, Vec3Mm::new(3_000, -3_500, 9_000)),
            prev_position: Some(WorldPos::new(landing, Vec3Mm::new(3_000, -3_500, 9_000))),
            rotation_q30: None,
            prev_rotation_q30: None,
            shape: None,
            flags: 0,
        };
        let snapshot = adapter
            .build_snapshot(
                Tick(0),
                WorldPos::new(landing, Vec3Mm::ZERO),
                CameraPose::new(0.0, 0.0),
                std::slice::from_ref(&instance),
            )
            .expect("snapshot");
        adapter
            .build_frame(snapshot, 0.5, [0.1, 0.12, 0.16, 1.0], Vec::new())
            .expect("frame")
            .with_id(frame_id)
    }

    /// `SceneFrame` has no setter for the id; tests need distinct ids to prove
    /// which frame got drawn, so rebuild the struct in place.
    trait WithId {
        fn with_id(self, id: u64) -> SceneFrame;
    }

    impl WithId for SceneFrame {
        fn with_id(mut self, id: u64) -> SceneFrame {
            self.frame_id = id;
            self
        }
    }

    #[test]
    fn hands_the_frame_to_the_backend_and_returns_the_hash() {
        let (mut adapter, landing) = setup();
        let mut thread = RenderThread::spawn(Fake::new(0));
        thread.submit_frame(frame(&mut adapter, landing, 7));
        let done = thread.take_timeout(Duration::from_secs(2)).expect("frame");
        assert_eq!(done.output.frame_id, 7);
        assert_eq!(
            done.output.pixels_hash,
            7u64.wrapping_mul(0x9E37_79B9_7F4A_7C15)
        );
        assert_eq!(thread.stats().rendered, 1);
        assert_eq!(thread.stats().dropped, 0);
        thread.shutdown();
    }

    #[test]
    fn a_new_handoff_replaces_the_waiting_one() {
        let (mut adapter, landing) = setup();
        // 40 ms per frame: three handoffs land while the first is drawing.
        let mut thread = RenderThread::spawn(Fake::new(40));
        thread.submit_frame(frame(&mut adapter, landing, 1));
        // Give the worker time to take frame 1 and start drawing it.
        thread::sleep(Duration::from_millis(10));
        let second = thread.submit_frame(frame(&mut adapter, landing, 2));
        let third = thread.submit_frame(frame(&mut adapter, landing, 3));
        assert_eq!(second, Handoff::Queued);
        assert_eq!(
            third,
            Handoff::Replaced {
                dropped_frame_id: 2
            }
        );
        // Frame 1 was already being drawn when 2 and 3 arrived, so it still
        // completes; 2 was replaced before the worker ever saw it.
        let first = thread
            .take_timeout(Duration::from_secs(2))
            .expect("frame 1");
        assert_eq!(first.output.frame_id, 1);
        let third = thread
            .take_timeout(Duration::from_secs(2))
            .expect("frame 3");
        assert_eq!(third.output.frame_id, 3);
        let stats = thread.stats();
        assert_eq!(stats.dropped, 1);
        assert!(stats.rendered <= 2, "drew {} frames", stats.rendered);
        thread.shutdown();
    }

    #[test]
    fn the_timestamp_is_the_handoff_not_the_pickup() {
        let (mut adapter, landing) = setup();
        let mut thread = RenderThread::spawn(Fake::new(20));
        let stamped = now_ns();
        thread.submit_frame_at(frame(&mut adapter, landing, 5), stamped);
        let done = thread.take_timeout(Duration::from_secs(2)).expect("frame");
        assert_eq!(done.captured_ns, stamped);
        assert!(done.age_ns(now_ns()) >= done.render_ns);
        assert!(done.age_ns(now_ns()) >= 20_000_000);
        thread.shutdown();
    }

    #[test]
    fn an_uncollected_frame_is_counted_stale_not_leaked() {
        let (mut adapter, landing) = setup();
        let mut thread = RenderThread::spawn(Fake::new(0));
        thread.submit_frame(frame(&mut adapter, landing, 1));
        thread::sleep(Duration::from_millis(30));
        thread.submit_frame(frame(&mut adapter, landing, 2));
        thread::sleep(Duration::from_millis(30));
        let done = thread.take_timeout(Duration::from_secs(2)).expect("frame");
        assert_eq!(done.output.frame_id, 2);
        // Frame 1 finished and sat there until frame 2 overwrote it.
        assert_eq!(thread.stats().stale, 1);
        thread.shutdown();
    }

    #[test]
    fn try_take_does_not_block_and_may_be_empty() {
        let mut thread = RenderThread::spawn(Fake::new(30));
        assert!(thread.try_take().is_none());
        assert!(thread.error().is_none());
        assert_eq!(thread.pending(), 0);
        thread.shutdown();
    }

    #[test]
    fn shutdown_draws_what_is_pending_and_leaves_nothing_running() {
        let (mut adapter, landing) = setup();
        let mut thread = RenderThread::spawn(Fake::new(10));
        thread.submit_frame(frame(&mut adapter, landing, 9));
        thread.shutdown();
        // The frame was pending at shutdown, so it must have been drawn.
        assert_eq!(thread.stats().rendered, 1);
        assert_eq!(thread.stats().dropped, 0);
    }
}
