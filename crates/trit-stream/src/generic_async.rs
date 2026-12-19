//! Background generic scene preloading, built on [`trit_jobs`].
//!
//! [`GenericAsyncSceneLoader`] is the generic-scene sibling of
//! [`AsyncSceneLoader`](crate::AsyncSceneLoader). It reuses the same
//! [`AsyncSceneConfig`], validation errors ([`AsyncLoadConfigError`]),
//! request errors ([`AsyncLoadError`]) and id type ([`SceneLoadId`]), but its
//! workers parse plain [`trit_scene::Scene`] documents and its
//! [`poll`](GenericAsyncSceneLoader::poll) composes finished scenes into a
//! caller-supplied host [`Scene`] via [`Scene::compose`]`(&scene, None)`.
//!
//! # Contract
//!
//! - **Ids.** [`GenericAsyncSceneLoader::request`] hands out [`SceneLoadId`]s
//!   starting at 1, increasing by one per accepted request, never reused.
//!   Rejected requests ([`AsyncLoadError::QueueFull`],
//!   [`AsyncLoadError::IdExhausted`], [`AsyncLoadError::Submit`]) consume no id.
//! - **In-flight limit.** A request counts against
//!   [`AsyncSceneConfig::max_in_flight`] and
//!   [`GenericAsyncSceneLoader::pending_count`] from acceptance until its result
//!   is delivered in a report or the request is cancelled. A request whose
//!   worker job already finished still counts until a poll harvests it, and a
//!   successfully parsed scene buffered because `max_attach` was exhausted
//!   keeps counting until it is attached. When the limit is reached,
//!   [`GenericAsyncSceneLoader::request`] fails immediately with
//!   [`AsyncLoadError::QueueFull`] and submits no work.
//! - **Bounded reads.** Workers read at most `max_scene_bytes + 1` bytes per
//!   file (a metadata pre-check plus `Read::take`), so an oversized file is
//!   rejected with [`GenericAsyncLoadFailure::TooLarge`] without being loaded
//!   whole. The bytes are validated as UTF-8 and parsed with
//!   [`Scene::from_text`]; parser errors are preserved unchanged as
//!   [`GenericAsyncLoadFailure::Scene`]. A directory is reported as
//!   [`GenericAsyncLoadFailure::Io`] with an explicit message; an empty file
//!   surfaces as [`GenericAsyncLoadFailure::Scene`] wrapping the parser's
//!   `empty scene file` error.
//! - **Delivery.** [`GenericAsyncSceneLoader::poll`] never blocks. It harvests
//!   finished jobs, emits cancellation notices and failures observed in that
//!   call, and attaches ready scenes in ascending id (submission) order, at
//!   most `max_attach` successful attaches per call. Attaching always composes
//!   with `parent = None`, so every root of the parsed scene becomes a host
//!   root; the returned [`SceneMapping`] carries the new ids and roots. A
//!   compose failure (for example a host entity limit) is reported as
//!   [`GenericAsyncLoadFailure::Compose`] without modifying the host, consumes
//!   no attach budget, and does not stop later ready scenes in the same poll.
//!   Failure and [`Cancelled`](GenericAsyncLoadFailure::Cancelled) notices
//!   never touch the host and are reported even when `max_attach == 0`.
//!   Scenes not attached yet stay buffered inside the loader and are counted by
//!   [`GenericAsyncReport::pending`] and
//!   [`GenericAsyncSceneLoader::pending_count`]. Each request's result appears
//!   in exactly one report, sorted by ascending id.
//! - **Cancellation.** [`GenericAsyncSceneLoader::cancel`] succeeds for any
//!   request whose result has not been delivered yet, including one whose
//!   worker job already finished and one whose parsed scene is buffered for a
//!   later attach. It frees the in-flight slot immediately, discards the
//!   pending outcome, and queues exactly one
//!   [`GenericAsyncLoadFailure::Cancelled`] result for the next poll. A queued
//!   job is removed from the job queue and never runs; a running job cannot be
//!   preempted, so it runs to completion on its worker thread while its result
//!   is discarded. Cancelling an unknown id, an already cancelled request, or a
//!   request whose result was already reported returns `false`.
//! - **Host.** Only [`Scene::compose`] is called, and only from `poll` on the
//!   caller's thread. The loader never despawns or modifies existing host
//!   entities, and never touches the host for a failure or cancellation.
//!   Entities already present in the host are never counted against any limit.
//! - **Drop.** Dropping the loader drops its [`JobSystem`], which cancels
//!   queued jobs, waits for already running jobs to return, and joins the
//!   workers. Worker jobs are bounded reads and parses, so this never depends
//!   on an unbounded job; buffered scenes or notices still held by the loader
//!   are discarded without touching the host.

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::error::Error;
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use trit_jobs::{JobError, JobHandle, JobSystem};
use trit_scene::{Scene, SceneError, SceneMapping};

use crate::async_loader::{
    AsyncLoadConfigError, AsyncLoadError, AsyncSceneConfig, SceneLoadId, MAX_ASYNC_IN_FLIGHT,
    MAX_ASYNC_SCENE_BYTES, MAX_ASYNC_WORKERS,
};

/// Why a single asynchronous generic scene load did not produce an attached
/// mapping.
///
/// Failures are isolated: they never modify the host [`Scene`] and never stop
/// other requests.
#[derive(Debug)]
pub enum GenericAsyncLoadFailure {
    /// The file was larger than `max_scene_bytes`; it was not read whole.
    TooLarge {
        /// Actual byte size (metadata length, or `limit + 1` when the file grew
        /// after the metadata check).
        bytes: u64,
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
    /// The text was valid UTF-8 but [`Scene::from_text`] rejected it; the
    /// parser error is preserved unchanged. An empty file surfaces here as a
    /// parse error with message `empty scene file`.
    Scene(SceneError),
    /// The worker parsed the scene, but [`Scene::compose`] rejected it when
    /// `poll` tried to attach it to the host; the host was left unchanged.
    Compose(SceneError),
    /// The request was cancelled before its result was reported.
    Cancelled,
    /// The worker job panicked; the message comes from the job system's panic
    /// isolation.
    Panicked(String),
    /// The job system reported an unexpected error for a finished job.
    Worker(String),
}

impl fmt::Display for GenericAsyncLoadFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { bytes, limit } => write!(
                f,
                "scene file of {bytes} bytes exceeds the configured limit of {limit} bytes"
            ),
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
            Self::Compose(error) => write!(f, "could not compose scene into host: {error}"),
            Self::Cancelled => f.write_str("scene load was cancelled"),
            Self::Panicked(message) => write!(f, "scene loader job panicked: {message}"),
            Self::Worker(message) => write!(f, "scene loader job failed: {message}"),
        }
    }
}

impl Error for GenericAsyncLoadFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Scene(error) | Self::Compose(error) => Some(error),
            Self::TooLarge { .. }
            | Self::Io(_)
            | Self::InvalidUtf8 { .. }
            | Self::Cancelled
            | Self::Panicked(_)
            | Self::Worker(_) => None,
        }
    }
}

/// One generic request's outcome, delivered once by
/// [`GenericAsyncSceneLoader::poll`].
#[derive(Debug)]
pub struct GenericSceneLoadResult {
    /// Request id.
    pub id: SceneLoadId,
    /// Path exactly as passed to [`GenericAsyncSceneLoader::request`].
    pub path: PathBuf,
    /// Host mapping of the composed scene (attached with `parent = None`), or
    /// why the request failed.
    pub outcome: Result<SceneMapping, GenericAsyncLoadFailure>,
}

/// Result of one [`GenericAsyncSceneLoader::poll`] call.
#[derive(Debug, Default)]
pub struct GenericAsyncReport {
    /// Results delivered by this poll, sorted by ascending [`SceneLoadId`].
    /// Each request's result appears in exactly one report. Successful
    /// entries were composed into the host in the same order as listed here.
    pub completed: Vec<GenericSceneLoadResult>,
    /// Live requests still inside the loader after this poll: jobs still
    /// running, or parsed scenes buffered because `max_attach` was exhausted.
    /// Equals [`GenericAsyncSceneLoader::pending_count`] at return time.
    /// Cancelled requests and requests whose results appear in `completed` are
    /// not counted.
    pub pending: usize,
}

/// Background generic scene preloader backed by a [`JobSystem`].
///
/// See the [module documentation](self) for the scheduling, cancellation,
/// delivery and host contract. The loader does not own a host scene:
/// [`poll`](Self::poll) receives it, and the [`SceneMapping`]s it reports are
/// only meaningful for the host passed to that poll. Pair one loader with the
/// host scene it feeds.
///
/// ```no_run
/// use trit_scene::Scene;
/// use trit_stream::{AsyncSceneConfig, GenericAsyncSceneLoader};
///
/// # fn demo() -> Result<(), Box<dyn std::error::Error>> {
/// let mut host = Scene::new();
/// let mut loader = GenericAsyncSceneLoader::new(AsyncSceneConfig::default())?;
/// let _id = loader.request("scenes/start.trit")?;
/// // Per frame: poll never blocks and attaches at most two ready scenes.
/// let report = loader.poll(&mut host, 2);
/// for result in &report.completed {
///     println!("scene load {}: {:?}", result.id, result.outcome);
/// }
/// # Ok(())
/// # }
/// ```
pub struct GenericAsyncSceneLoader {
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
    Ready(Box<Scene>),
}

struct CancelledRequest {
    id: SceneLoadId,
    path: PathBuf,
}

type WorkerResult = Result<Scene, GenericAsyncLoadFailure>;

impl GenericAsyncSceneLoader {
    /// Creates a loader from `config` after validating its limits.
    ///
    /// Repetition of the [`AsyncSceneConfig`] rules: `max_in_flight` must be in
    /// `1..=1024`, `max_scene_bytes` in `1..=256 MiB`, and the worker count is
    /// validated by [`JobSystem::new`] (mapped to
    /// [`AsyncLoadConfigError::ZeroWorkers`] /
    /// [`AsyncLoadConfigError::TooManyWorkers`]). No request is submitted and
    /// no host scene is touched.
    pub fn new(config: AsyncSceneConfig) -> Result<Self, AsyncLoadConfigError> {
        validate_generic_limits(config.max_in_flight, config.max_scene_bytes)?;
        let system = JobSystem::new(config.workers).map_err(map_generic_startup_error)?;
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

    /// Number of live requests: jobs in flight plus parsed scenes buffered for
    /// a later attach.
    ///
    /// This is the number checked against
    /// [`AsyncSceneConfig::max_in_flight`]. Cancelled requests stop counting
    /// as soon as [`cancel`](Self::cancel) returns `true`; their pending
    /// [`Cancelled`](GenericAsyncLoadFailure::Cancelled) notice is not a live
    /// request.
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Number of live requests whose worker job has not been harvested yet.
    ///
    /// A finished job still counts here until a [`poll`](Self::poll) harvests
    /// it; requests already harvested into buffered scenes are counted by
    /// [`ready_count`](Self::ready_count) instead.
    pub fn in_flight(&self) -> usize {
        self.pending
            .iter()
            .filter(|entry| matches!(&entry.state, RequestState::InFlight(_)))
            .count()
    }

    /// Number of worker threads owned by the loader.
    pub fn worker_count(&self) -> usize {
        self.system.workers()
    }

    /// Parsed scenes currently buffered inside the loader because a poll has
    /// not attached them yet (`max_attach` was zero or too small).
    ///
    /// Buffered scenes are part of [`pending_count`](Self::pending_count) and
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
    /// validates UTF-8 and parses the scene into a [`Scene`]; it never touches
    /// the host. If `max_in_flight` requests are already live, returns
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

    /// Harvests finished work without blocking and composes up to `max_attach`
    /// ready scenes into `host`.
    ///
    /// Cancellation notices and failures observed in this call are always
    /// reported, regardless of `max_attach`. Ready scenes are attached in
    /// ascending [`SceneLoadId`] order via [`Scene::compose`]`(&scene, None)`,
    /// so every root of the parsed scene becomes a host root. A compose
    /// failure is reported as [`GenericAsyncLoadFailure::Compose`], leaves the
    /// host unchanged and consumes no attach budget. With `max_attach == 0` no
    /// attach happens and ready scenes stay buffered, counted by
    /// [`GenericAsyncReport::pending`] and
    /// [`pending_count`](Self::pending_count). The returned report is sorted
    /// by id and every result is delivered exactly once.
    pub fn poll(&mut self, host: &mut Scene, max_attach: usize) -> GenericAsyncReport {
        let mut completed = Vec::new();

        // Cancellation notices are delivered once and never touch the host.
        for notice in self.cancelled.drain(..) {
            completed.push(GenericSceneLoadResult {
                id: notice.id,
                path: notice.path,
                outcome: Err(GenericAsyncLoadFailure::Cancelled),
            });
        }

        // Harvest finished jobs.
        let mut index = 0usize;
        while index < self.pending.len() {
            let mut loaded: Option<Scene> = None;
            let mut failed: Option<GenericAsyncLoadFailure> = None;
            if let Some(entry) = self.pending.get_mut(index) {
                if let RequestState::InFlight(handle) = &mut entry.state {
                    match handle.try_take() {
                        None => {}
                        Some(Ok(Ok(scene))) => loaded = Some(scene),
                        Some(Ok(Err(error))) => failed = Some(error),
                        Some(Err(error)) => failed = Some(failure_from_job_error(error)),
                    }
                }
                if let Some(scene) = loaded {
                    entry.state = RequestState::Ready(Box::new(scene));
                }
            }
            if let Some(error) = failed {
                if let Some(entry) = self.pending.remove(index) {
                    completed.push(GenericSceneLoadResult {
                        id: entry.id,
                        path: entry.path,
                        outcome: Err(error),
                    });
                }
                continue;
            }
            index += 1;
        }

        // Attach ready scenes in ascending id (submission) order, within budget.
        let mut attached = 0usize;
        let mut index = 0usize;
        while attached < max_attach && index < self.pending.len() {
            let is_ready = self
                .pending
                .get(index)
                .is_some_and(|entry| matches!(&entry.state, RequestState::Ready(_)));
            if !is_ready {
                index += 1;
                continue;
            }
            let Some(entry) = self.pending.remove(index) else {
                break;
            };
            let RequestState::Ready(scene) = entry.state else {
                continue;
            };
            match host.compose(&scene, None) {
                Ok(mapping) => {
                    completed.push(GenericSceneLoadResult {
                        id: entry.id,
                        path: entry.path,
                        outcome: Ok(mapping),
                    });
                    attached += 1;
                }
                Err(error) => {
                    completed.push(GenericSceneLoadResult {
                        id: entry.id,
                        path: entry.path,
                        outcome: Err(GenericAsyncLoadFailure::Compose(error)),
                    });
                }
            }
            // Do not advance `index`: removing the entry shifted the next one in.
        }

        completed.sort_by_key(|result| result.id);
        GenericAsyncReport {
            completed,
            pending: self.pending.len(),
        }
    }

    /// Cancels a request whose result has not been delivered yet.
    ///
    /// Returns `true` only if `id` was live (in flight, finished but
    /// unreported, or buffered as a ready scene). The request's in-flight slot
    /// is freed immediately, any pending outcome is discarded, and exactly one
    /// [`GenericAsyncLoadFailure::Cancelled`] result is queued for the next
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
        // outcome) or an already parsed scene, so a cancelled request never
        // attaches.
        drop(state);
        self.cancelled.push_back(CancelledRequest {
            id: request_id,
            path,
        });
        true
    }
}

fn validate_generic_limits(
    max_in_flight: usize,
    max_scene_bytes: u64,
) -> Result<(), AsyncLoadConfigError> {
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

fn map_generic_startup_error(error: JobError) -> AsyncLoadConfigError {
    match error {
        JobError::ZeroWorkers => AsyncLoadConfigError::ZeroWorkers,
        JobError::TooManyWorkers => AsyncLoadConfigError::TooManyWorkers {
            max: MAX_ASYNC_WORKERS,
        },
        other => AsyncLoadConfigError::WorkerStartup(other.to_string()),
    }
}

fn failure_from_job_error(error: JobError) -> GenericAsyncLoadFailure {
    match error {
        JobError::Cancelled => GenericAsyncLoadFailure::Cancelled,
        JobError::Panicked(message) => GenericAsyncLoadFailure::Panicked(message),
        other => GenericAsyncLoadFailure::Worker(other.to_string()),
    }
}

/// Runs on a worker thread: bounded read, UTF-8 check, generic scene parse.
///
/// Never reads more than `limit + 1` bytes: the metadata length is checked
/// first, and `Read::take` caps the actual read even if the file grows between
/// the check and the read.
fn load_scene_bounded(path: &Path, limit: u64) -> WorkerResult {
    let metadata = fs::metadata(path).map_err(|error| {
        GenericAsyncLoadFailure::Io(format!("cannot inspect `{}`: {error}", path.display()))
    })?;
    if metadata.is_dir() {
        return Err(GenericAsyncLoadFailure::Io(format!(
            "`{}` is a directory, not a scene file",
            path.display()
        )));
    }
    if metadata.len() > limit {
        return Err(GenericAsyncLoadFailure::TooLarge {
            bytes: metadata.len(),
            limit,
        });
    }

    let file = File::open(path).map_err(|error| {
        GenericAsyncLoadFailure::Io(format!("cannot open `{}`: {error}", path.display()))
    })?;
    let read_limit = limit.saturating_add(1);
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(read_limit)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            GenericAsyncLoadFailure::Io(format!("cannot read `{}`: {error}", path.display()))
        })?;
    if bytes.len() as u64 > limit {
        return Err(GenericAsyncLoadFailure::TooLarge {
            bytes: bytes.len() as u64,
            limit,
        });
    }

    let text = String::from_utf8(bytes).map_err(|error| {
        let utf8 = error.utf8_error();
        GenericAsyncLoadFailure::InvalidUtf8 {
            valid_up_to: utf8.valid_up_to(),
            error_len: utf8.error_len(),
        }
    })?;
    Scene::from_text(&text).map_err(GenericAsyncLoadFailure::Scene)
}
