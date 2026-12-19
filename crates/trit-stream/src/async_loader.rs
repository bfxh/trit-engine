//! Background scene preloading for a [`Runtime`], built on [`trit_jobs`].
//!
//! [`crate::SceneStreamer`] schedules scene files synchronously on the calling
//! thread. [`AsyncSceneLoader`] is the complementary primitive: it owns a
//! fixed-size [`JobSystem`] and performs bounded file reads and scene parsing
//! on worker threads without holding a [`Runtime`]. Completed worlds are
//! attached later, without blocking, by [`AsyncSceneLoader::poll`].
//!
//! # Contract
//!
//! - **Ids.** [`AsyncSceneLoader::request`] hands out [`SceneLoadId`]s starting
//!   at 1, increasing by one per accepted request, never reused. Rejected
//!   requests ([`AsyncLoadError::QueueFull`], [`AsyncLoadError::IdExhausted`],
//!   [`AsyncLoadError::Submit`]) consume no id.
//! - **In-flight limit.** A request counts against
//!   [`AsyncSceneConfig::max_in_flight`] and
//!   [`AsyncSceneLoader::pending_count`] from acceptance until its result is
//!   delivered in a report or the request is cancelled. A request whose worker
//!   job already finished still counts until a poll harvests it, and a
//!   successfully loaded world buffered because `max_attach` was exhausted
//!   keeps counting until it is attached. When the limit is reached,
//!   [`AsyncSceneLoader::request`] fails immediately with
//!   [`AsyncLoadError::QueueFull`] and submits no work.
//! - **Bounded reads.** Workers read at most `max_scene_bytes + 1` bytes per
//!   file (a metadata pre-check plus `Read::take`), so an oversized file is
//!   rejected with [`AsyncLoadFailure::TooLarge`] without being loaded whole.
//!   The bytes are validated as UTF-8 and parsed with
//!   [`World::from_scene_text`]; parser errors are preserved unchanged as
//!   [`AsyncLoadFailure::Scene`]. A directory is reported as
//!   [`AsyncLoadFailure::Io`] with an explicit message; an empty file surfaces
//!   as [`AsyncLoadFailure::Scene`] wrapping the parser's `empty scene file`
//!   error.
//! - **Delivery.** [`AsyncSceneLoader::poll`] never blocks. It harvests
//!   finished jobs, emits cancellation notices and failures observed in that
//!   call, and attaches ready worlds in ascending id (submission) order, at
//!   most `max_attach` per call. [`AsyncLoadReport::completed`] is sorted by
//!   ascending id and each request's result appears in exactly one report.
//!   `max_attach` bounds only successful attaches: failures and
//!   [`AsyncLoadFailure::Cancelled`] notices never touch the runtime and are
//!   reported even when `max_attach == 0`. Completed worlds not attached yet
//!   stay buffered inside the loader and are counted by
//!   [`AsyncLoadReport::pending`] and [`AsyncSceneLoader::pending_count`].
//! - **Cancellation.** [`AsyncSceneLoader::cancel`] succeeds for any request
//!   whose result has not been delivered yet, including one whose worker job
//!   already finished and one whose world is buffered for a later attach. It
//!   frees the in-flight slot immediately, discards the pending outcome, and
//!   queues exactly one [`AsyncLoadFailure::Cancelled`] result for the next
//!   poll. A queued job is removed from the job queue and never runs; a running
//!   job cannot be preempted, so it runs to completion on its worker thread
//!   while its result is discarded. Cancelling an unknown id, an already
//!   cancelled request, or a request whose result was already reported returns
//!   `false`.
//! - **Runtime.** Only the public [`Runtime::attach_scene`] API is used, and
//!   only from `poll` on the caller's thread. The loader never removes scenes,
//!   never switches the active scene, and never touches the runtime for a
//!   failure or cancellation. Caller-attached scenes and their [`SceneId`]s
//!   are untouched. If the runtime had no scenes, the runtime's own rule makes
//!   the first attached scene active.
//! - **Drop.** Dropping the loader drops its [`JobSystem`], which cancels
//!   queued jobs, waits for already running jobs to return, and joins the
//!   workers. Worker jobs are bounded reads and parses, so this never depends
//!   on an unbounded job; worlds or notices still held by the loader are
//!   discarded without attaching.

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::error::Error;
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use trit_jobs::{JobError, JobHandle, JobSystem};
use trit_runtime::{Runtime, SceneError, SceneId};
use trit_world::World;

/// Largest worker count accepted by [`AsyncSceneLoader::new`].
///
/// Mirrors the job system's own limit of 256 worker threads.
pub const MAX_ASYNC_WORKERS: usize = trit_jobs::MAX_WORKERS;

/// Largest `max_in_flight` value accepted by [`AsyncSceneLoader::new`].
pub const MAX_ASYNC_IN_FLIGHT: usize = 1024;

/// Largest `max_scene_bytes` value accepted by [`AsyncSceneLoader::new`] (256 MiB).
pub const MAX_ASYNC_SCENE_BYTES: u64 = 256 * 1024 * 1024;

/// Limits for an [`AsyncSceneLoader`].
///
/// [`AsyncSceneConfig::default`] uses 2 workers, 8 in-flight requests and a
/// 16 MiB scene size limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AsyncSceneConfig {
    /// Number of background worker threads; must be in `1..=256`.
    pub workers: usize,
    /// Maximum number of live requests (in flight, finished but unreported, or
    /// loaded worlds waiting to be attached); must be in `1..=1024`.
    pub max_in_flight: usize,
    /// Maximum scene file size in bytes a worker accepts; must be in
    /// `1..=268_435_456` (256 MiB).
    pub max_scene_bytes: u64,
}

impl Default for AsyncSceneConfig {
    fn default() -> Self {
        Self {
            workers: 2,
            max_in_flight: 8,
            max_scene_bytes: 16 * 1024 * 1024,
        }
    }
}

impl AsyncSceneConfig {
    /// Builds a configuration after validating every field.
    ///
    /// `workers` must be in `1..=256` (the same range the job system enforces),
    /// `max_in_flight` must be in `1..=1024` and `max_scene_bytes` must be in
    /// `1..=268_435_456` (256 MiB).
    pub fn new(
        workers: usize,
        max_in_flight: usize,
        max_scene_bytes: u64,
    ) -> Result<Self, AsyncLoadConfigError> {
        if workers == 0 {
            return Err(AsyncLoadConfigError::ZeroWorkers);
        }
        if workers > MAX_ASYNC_WORKERS {
            return Err(AsyncLoadConfigError::TooManyWorkers {
                max: MAX_ASYNC_WORKERS,
            });
        }
        validate_limits(max_in_flight, max_scene_bytes)?;
        Ok(Self {
            workers,
            max_in_flight,
            max_scene_bytes,
        })
    }
}

/// Why an [`AsyncSceneConfig`] or [`AsyncSceneLoader::new`] was rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AsyncLoadConfigError {
    /// `workers` was zero; at least one worker thread is required.
    ZeroWorkers,
    /// `workers` exceeded [`MAX_ASYNC_WORKERS`], or the OS refused to spawn a
    /// worker thread.
    TooManyWorkers {
        /// Largest accepted worker count.
        max: usize,
    },
    /// `max_in_flight` was zero.
    ZeroMaxInFlight,
    /// `max_in_flight` exceeded [`MAX_ASYNC_IN_FLIGHT`].
    MaxInFlightTooLarge {
        /// Rejected value.
        limit: usize,
        /// Largest accepted value.
        max: usize,
    },
    /// `max_scene_bytes` was zero.
    ZeroMaxSceneBytes,
    /// `max_scene_bytes` exceeded [`MAX_ASYNC_SCENE_BYTES`].
    MaxSceneBytesTooLarge {
        /// Rejected value.
        limit: u64,
        /// Largest accepted value.
        max: u64,
    },
    /// The job system failed to start for a reason other than the worker count.
    WorkerStartup(String),
}

impl fmt::Display for AsyncLoadConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroWorkers => f.write_str("async scene loader requires at least one worker"),
            Self::TooManyWorkers { max } => write!(
                f,
                "async scene loader accepts at most {max} workers (or a worker thread could not be spawned)"
            ),
            Self::ZeroMaxInFlight => f.write_str("max_in_flight must be greater than zero"),
            Self::MaxInFlightTooLarge { limit, max } => {
                write!(f, "max_in_flight {limit} exceeds the maximum of {max}")
            }
            Self::ZeroMaxSceneBytes => f.write_str("max_scene_bytes must be greater than zero"),
            Self::MaxSceneBytesTooLarge { limit, max } => {
                write!(f, "max_scene_bytes {limit} exceeds the maximum of {max}")
            }
            Self::WorkerStartup(message) => write!(f, "could not start scene workers: {message}"),
        }
    }
}

impl Error for AsyncLoadConfigError {}

/// Why a single asynchronous scene load did not produce an attached scene.
///
/// Failures are isolated: they never modify the [`Runtime`] and never stop
/// other requests.
#[derive(Debug)]
pub enum AsyncLoadFailure {
    /// The file was larger than `max_scene_bytes`; it was not read whole.
    TooLarge {
        /// Configured byte limit.
        limit: u64,
    },
    /// The path could not be inspected, opened or read, or it is not a file (a
    /// directory is reported here with an explicit message).
    Io(String),
    /// The file contents were not valid UTF-8.
    InvalidUtf8 {
        /// Byte offset of the first invalid sequence.
        valid_up_to: usize,
        /// Length in bytes of the invalid sequence, if known.
        error_len: Option<usize>,
    },
    /// The text was valid UTF-8 but [`World::from_scene_text`] rejected it; the
    /// parser error is preserved unchanged. An empty file surfaces here as
    /// [`SceneError::Parse`] with message `empty scene file`.
    Scene(SceneError),
    /// The request was cancelled before its result was reported.
    Cancelled,
    /// The worker job panicked; the message comes from the job system's panic
    /// isolation.
    Panicked(String),
    /// The job system reported an unexpected error for a finished job.
    Worker(String),
}

impl fmt::Display for AsyncLoadFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { limit } => {
                write!(f, "scene file exceeds the configured limit of {limit} bytes")
            }
            Self::Io(message) => write!(f, "scene I/O error: {message}"),
            Self::InvalidUtf8 {
                valid_up_to,
                error_len,
            } => match error_len {
                Some(length) => write!(
                    f,
                    "scene file is not valid UTF-8: invalid {length}-byte sequence at byte {valid_up_to}"
                ),
                None => write!(
                    f,
                    "scene file is not valid UTF-8: truncated sequence at byte {valid_up_to}"
                ),
            },
            Self::Scene(error) => write!(f, "{error}"),
            Self::Cancelled => f.write_str("scene load was cancelled"),
            Self::Panicked(message) => write!(f, "scene loader job panicked: {message}"),
            Self::Worker(message) => write!(f, "scene loader job failed: {message}"),
        }
    }
}

impl Error for AsyncLoadFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Scene(error) => Some(error),
            Self::TooLarge { .. }
            | Self::Io(_)
            | Self::InvalidUtf8 { .. }
            | Self::Cancelled
            | Self::Panicked(_)
            | Self::Worker(_) => None,
        }
    }
}

/// Why [`AsyncSceneLoader::request`] rejected a path.
///
/// Rejections happen synchronously before any work is submitted and never
/// consume a [`SceneLoadId`]; they therefore never appear in a report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AsyncLoadError {
    /// The loader already has `max_in_flight` live requests (including finished
    /// but unreported ones and loaded worlds waiting for a poll to attach
    /// them).
    QueueFull {
        /// Configured in-flight limit.
        limit: usize,
    },
    /// No further [`SceneLoadId`] can be issued without wrapping.
    IdExhausted,
    /// The job system refused the submission.
    Submit(JobError),
}

impl fmt::Display for AsyncLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::QueueFull { limit } => write!(
                f,
                "async scene loader is at its in-flight limit of {limit} requests"
            ),
            Self::IdExhausted => f.write_str("scene load id space is exhausted"),
            Self::Submit(error) => write!(f, "could not submit scene load job: {error}"),
        }
    }
}

impl Error for AsyncLoadError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Submit(error) => Some(error),
            Self::QueueFull { .. } | Self::IdExhausted => None,
        }
    }
}

/// Identifier of one asynchronous scene load request.
///
/// Ids start at 1, increase by one per accepted [`AsyncSceneLoader::request`],
/// and are never reused, including after cancellation or completion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SceneLoadId(pub u64);

impl SceneLoadId {
    /// Returns the numeric id.
    pub fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for SceneLoadId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<SceneLoadId> for u64 {
    fn from(id: SceneLoadId) -> Self {
        id.0
    }
}

/// One request's outcome, delivered once by [`AsyncSceneLoader::poll`].
#[derive(Debug)]
pub struct SceneLoadResult {
    /// Request id.
    pub id: SceneLoadId,
    /// Path exactly as passed to [`AsyncSceneLoader::request`].
    pub path: PathBuf,
    /// Runtime handle of the attached scene, or why the request failed.
    pub outcome: Result<SceneId, AsyncLoadFailure>,
}

/// Result of one [`AsyncSceneLoader::poll`] call.
#[derive(Debug, Default)]
pub struct AsyncLoadReport {
    /// Results delivered by this poll, sorted by ascending [`SceneLoadId`].
    /// Each request's result appears in exactly one report. Successful
    /// entries were attached to the runtime in the same order as listed here.
    pub completed: Vec<SceneLoadResult>,
    /// Live requests still inside the loader after this poll: jobs still
    /// running, or loaded worlds buffered because `max_attach` was exhausted.
    /// Equals [`AsyncSceneLoader::pending_count`] at return time. Cancelled
    /// requests and requests whose results appear in `completed` are not
    /// counted.
    pub pending: usize,
}

/// Background scene preloader backed by a [`JobSystem`].
///
/// See the [module documentation](self) for the scheduling, cancellation and
/// delivery contract. The loader does not own a runtime: [`poll`](Self::poll)
/// receives it, and the [`SceneId`]s it reports are only meaningful to the
/// runtime passed to that poll. Like a streamer, pair one loader with the
/// runtime it feeds.
///
/// ```no_run
/// use trit_kernel::prelude::*;
/// use trit_runtime::Runtime;
/// use trit_stream::{AsyncSceneConfig, AsyncSceneLoader};
///
/// # fn demo() -> Result<(), Box<dyn std::error::Error>> {
/// let mut frames = FrameGraph::new();
/// let root = frames.add_root("Universe", FrameKind::Universe)?;
/// let frame = frames.add_child(
///     root,
///     "World",
///     FrameKind::Planet,
///     FrameTransform::from_translation(Vec3Mm::ZERO),
/// )?;
/// let mut runtime = Runtime::new(frames, WorldPos::new(frame, Vec3Mm::ZERO), 0.022, 89.0);
///
/// let mut loader = AsyncSceneLoader::new(AsyncSceneConfig::default())?;
/// let _id = loader.request("scenes/start.trit")?;
/// // Per frame: poll never blocks and attaches at most two ready scenes.
/// let report = loader.poll(&mut runtime, 2);
/// for result in &report.completed {
///     println!("scene load {}: {:?}", result.id, result.outcome);
/// }
/// # Ok(())
/// # }
/// ```
pub struct AsyncSceneLoader {
    config: AsyncSceneConfig,
    // Declared before `pending` so the job system shuts down and joins its
    // workers before the stored handles are dropped.
    system: JobSystem,
    pending: VecDeque<PendingRequest>,
    cancelled: VecDeque<CancelledRequest>,
    next_id: u64,
}

struct PendingRequest {
    id: SceneLoadId,
    path: PathBuf,
    state: RequestState,
}

enum RequestState {
    InFlight(JobHandle<WorkerResult>),
    Ready(Box<World>),
}

struct CancelledRequest {
    id: SceneLoadId,
    path: PathBuf,
}

type WorkerResult = Result<World, AsyncLoadFailure>;

impl AsyncSceneLoader {
    /// Creates a loader from `config` after validating its limits.
    ///
    /// `max_in_flight` is checked against `1..=1024`, `max_scene_bytes`
    /// against `1..=256 MiB`, and the worker count is validated by
    /// [`JobSystem::new`] (mapped to [`AsyncLoadConfigError::ZeroWorkers`] /
    /// [`AsyncLoadConfigError::TooManyWorkers`]). No request is submitted and
    /// no runtime is touched.
    pub fn new(config: AsyncSceneConfig) -> Result<Self, AsyncLoadConfigError> {
        validate_limits(config.max_in_flight, config.max_scene_bytes)?;
        let system = JobSystem::new(config.workers).map_err(map_startup_error)?;
        Ok(Self {
            config,
            system,
            pending: VecDeque::new(),
            cancelled: VecDeque::new(),
            next_id: 1,
        })
    }

    /// The configuration in effect.
    pub fn config(&self) -> AsyncSceneConfig {
        self.config
    }

    /// Number of live requests: jobs in flight plus loaded worlds buffered for
    /// a later attach.
    ///
    /// This is the number checked against
    /// [`AsyncSceneConfig::max_in_flight`]. Cancelled requests stop counting
    /// as soon as [`cancel`](Self::cancel) returns `true`; their pending
    /// [`Cancelled`](AsyncLoadFailure::Cancelled) notice is not a live request.
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Number of worker threads owned by the loader.
    pub fn worker_count(&self) -> usize {
        self.system.workers()
    }

    /// Completed worlds currently buffered inside the loader because a poll
    /// has not attached them yet (`max_attach` was zero or too small).
    ///
    /// Buffered worlds are part of [`pending_count`](Self::pending_count) and
    /// still occupy their in-flight slots.
    pub fn ready_count(&self) -> usize {
        self.pending
            .iter()
            .filter(|entry| matches!(&entry.state, RequestState::Ready(_)))
            .count()
    }

    /// Submits a background load for `path` and returns its id immediately.
    ///
    /// The worker reads at most `max_scene_bytes` (plus one detection byte),
    /// validates UTF-8 and parses the scene into a [`World`]; it never touches
    /// a runtime. If `max_in_flight` requests are already live, returns
    /// [`AsyncLoadError::QueueFull`] without submitting or consuming an id.
    /// I/O and parse errors are reported later, once, by
    /// [`poll`](Self::poll).
    pub fn request(&mut self, path: impl Into<PathBuf>) -> Result<SceneLoadId, AsyncLoadError> {
        if self.pending.len() >= self.config.max_in_flight {
            return Err(AsyncLoadError::QueueFull {
                limit: self.config.max_in_flight,
            });
        }
        let next_id = self
            .next_id
            .checked_add(1)
            .ok_or(AsyncLoadError::IdExhausted)?;
        let path = path.into();
        let job_path = path.clone();
        let limit = self.config.max_scene_bytes;
        let handle = self
            .system
            .submit(move || load_scene_bounded(&job_path, limit))
            .map_err(AsyncLoadError::Submit)?;
        let id = SceneLoadId(self.next_id);
        self.next_id = next_id;
        self.pending.push_back(PendingRequest {
            id,
            path,
            state: RequestState::InFlight(handle),
        });
        Ok(id)
    }

    /// Harvests finished work without blocking and attaches up to `max_attach`
    /// ready worlds to `runtime`.
    ///
    /// Cancellation notices and failures observed in this call are always
    /// reported, regardless of `max_attach`. Ready worlds are attached in
    /// ascending [`SceneLoadId`] order via [`Runtime::attach_scene`], so they
    /// only touch the runtime on success. With `max_attach == 0` no attach
    /// happens and ready worlds stay buffered, counted by
    /// [`AsyncLoadReport::pending`] and
    /// [`pending_count`](Self::pending_count). The returned report is sorted
    /// by id and every result is delivered exactly once.
    pub fn poll(&mut self, runtime: &mut Runtime, max_attach: usize) -> AsyncLoadReport {
        let mut completed = Vec::new();

        // Cancellation notices are delivered once and never touch the runtime.
        for notice in self.cancelled.drain(..) {
            completed.push(SceneLoadResult {
                id: notice.id,
                path: notice.path,
                outcome: Err(AsyncLoadFailure::Cancelled),
            });
        }

        // Harvest finished jobs.
        let mut index = 0usize;
        while index < self.pending.len() {
            let mut loaded: Option<World> = None;
            let mut failed: Option<AsyncLoadFailure> = None;
            if let Some(entry) = self.pending.get_mut(index) {
                if let RequestState::InFlight(handle) = &mut entry.state {
                    match handle.try_take() {
                        None => {}
                        Some(Ok(Ok(world))) => loaded = Some(world),
                        Some(Ok(Err(error))) => failed = Some(error),
                        Some(Err(error)) => failed = Some(failure_from_job_error(error)),
                    }
                }
                if let Some(world) = loaded {
                    entry.state = RequestState::Ready(Box::new(world));
                }
            }
            if let Some(error) = failed {
                if let Some(entry) = self.pending.remove(index) {
                    completed.push(SceneLoadResult {
                        id: entry.id,
                        path: entry.path,
                        outcome: Err(error),
                    });
                }
                continue;
            }
            index += 1;
        }

        // Attach ready worlds in ascending id (submission) order, within budget.
        let mut attached = 0usize;
        let mut index = 0usize;
        while attached < max_attach && index < self.pending.len() {
            let is_ready = self
                .pending
                .get(index)
                .is_some_and(|entry| matches!(&entry.state, RequestState::Ready(_)));
            if is_ready {
                if let Some(entry) = self.pending.remove(index) {
                    if let RequestState::Ready(world) = entry.state {
                        let scene_id = runtime.attach_scene(*world);
                        completed.push(SceneLoadResult {
                            id: entry.id,
                            path: entry.path,
                            outcome: Ok(scene_id),
                        });
                        attached += 1;
                        continue;
                    }
                }
            }
            index += 1;
        }

        completed.sort_by_key(|result| result.id);
        AsyncLoadReport {
            completed,
            pending: self.pending.len(),
        }
    }

    /// Cancels a request whose result has not been delivered yet.
    ///
    /// Returns `true` only if `id` was live (in flight, finished but
    /// unreported, or buffered as a ready world). The request's in-flight slot
    /// is freed immediately, any pending outcome is discarded, and exactly one
    /// [`AsyncLoadFailure::Cancelled`] result is queued for the next
    /// [`poll`](Self::poll). A queued job is removed from the job queue and
    /// never runs; a running job cannot be preempted and finishes on its
    /// worker thread with its result discarded. Returns `false` for unknown
    /// ids, requests cancelled earlier, and requests whose result was already
    /// reported (attached or failed).
    pub fn cancel(&mut self, id: SceneLoadId) -> bool {
        let Some(index) = self.pending.iter().position(|entry| entry.id == id) else {
            return false;
        };
        let Some(entry) = self.pending.remove(index) else {
            return false;
        };
        let PendingRequest {
            id: request_id,
            path,
            mut state,
        } = entry;
        if let RequestState::InFlight(handle) = &mut state {
            // Queued jobs are dropped from the job queue and never run; a
            // running job is only marked and cannot be preempted.
            let _ = handle.cancel();
        }
        // Dropping `state` discards an in-flight handle (and any stored
        // outcome) or an already parsed world, so a cancelled request never
        // attaches.
        drop(state);
        self.cancelled.push_back(CancelledRequest {
            id: request_id,
            path,
        });
        true
    }
}

fn validate_limits(max_in_flight: usize, max_scene_bytes: u64) -> Result<(), AsyncLoadConfigError> {
    if max_in_flight == 0 {
        return Err(AsyncLoadConfigError::ZeroMaxInFlight);
    }
    if max_in_flight > MAX_ASYNC_IN_FLIGHT {
        return Err(AsyncLoadConfigError::MaxInFlightTooLarge {
            limit: max_in_flight,
            max: MAX_ASYNC_IN_FLIGHT,
        });
    }
    if max_scene_bytes == 0 {
        return Err(AsyncLoadConfigError::ZeroMaxSceneBytes);
    }
    if max_scene_bytes > MAX_ASYNC_SCENE_BYTES {
        return Err(AsyncLoadConfigError::MaxSceneBytesTooLarge {
            limit: max_scene_bytes,
            max: MAX_ASYNC_SCENE_BYTES,
        });
    }
    Ok(())
}

fn map_startup_error(error: JobError) -> AsyncLoadConfigError {
    match error {
        JobError::ZeroWorkers => AsyncLoadConfigError::ZeroWorkers,
        JobError::TooManyWorkers => AsyncLoadConfigError::TooManyWorkers {
            max: MAX_ASYNC_WORKERS,
        },
        other => AsyncLoadConfigError::WorkerStartup(other.to_string()),
    }
}

fn failure_from_job_error(error: JobError) -> AsyncLoadFailure {
    match error {
        JobError::Cancelled => AsyncLoadFailure::Cancelled,
        JobError::Panicked(message) => AsyncLoadFailure::Panicked(message),
        other => AsyncLoadFailure::Worker(other.to_string()),
    }
}

/// Runs on a worker thread: bounded read, UTF-8 check, scene parse.
///
/// Never reads more than `limit + 1` bytes: the metadata length is checked
/// first, and `Read::take` caps the actual read even if the file grows between
/// the check and the read.
fn load_scene_bounded(path: &Path, limit: u64) -> WorkerResult {
    let metadata = fs::metadata(path).map_err(|error| {
        AsyncLoadFailure::Io(format!("cannot inspect `{}`: {error}", path.display()))
    })?;
    if metadata.is_dir() {
        return Err(AsyncLoadFailure::Io(format!(
            "`{}` is a directory, not a scene file",
            path.display()
        )));
    }
    if metadata.len() > limit {
        return Err(AsyncLoadFailure::TooLarge { limit });
    }

    let file = File::open(path).map_err(|error| {
        AsyncLoadFailure::Io(format!("cannot open `{}`: {error}", path.display()))
    })?;
    let read_limit = limit.saturating_add(1);
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(read_limit)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            AsyncLoadFailure::Io(format!("cannot read `{}`: {error}", path.display()))
        })?;
    if bytes.len() as u64 > limit {
        return Err(AsyncLoadFailure::TooLarge { limit });
    }

    let text = String::from_utf8(bytes).map_err(|error| {
        let utf8 = error.utf8_error();
        AsyncLoadFailure::InvalidUtf8 {
            valid_up_to: utf8.valid_up_to(),
            error_len: utf8.error_len(),
        }
    })?;
    World::from_scene_text(&text).map_err(AsyncLoadFailure::Scene)
}
