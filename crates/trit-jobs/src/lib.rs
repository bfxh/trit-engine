//! Bounded, std-only background jobs with cooperative cancellation and panic isolation.
//!
//! A [`JobSystem`] owns a fixed set of named worker threads and a FIFO queue.
//! [`JobSystem::submit`] returns a one-shot [`JobHandle`] that can poll, wait with
//! a timeout, or request cooperative cancellation. A panicking closure is caught
//! and reported as [`JobError::Panicked`] while the worker keeps running.
//!
//! Shutdown and drop close the queue, cancel queued jobs, let running jobs
//! finish and join the workers. Running code is never preempted, so a job that
//! never returns also blocks shutdown and drop.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::any::Any;
use std::collections::VecDeque;
use std::error::Error;
use std::fmt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

/// Largest worker count accepted by [`JobSystem::new`].
pub const MAX_WORKERS: usize = 256;

/// Identifier of a submitted job.
///
/// Ids start at 1, increase by one per successful submission and are never
/// reused by the same system.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct JobId(pub u64);

impl JobId {
    /// Returns the numeric id.
    pub fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<JobId> for u64 {
    fn from(id: JobId) -> Self {
        id.0
    }
}

impl From<u64> for JobId {
    fn from(id: u64) -> Self {
        Self(id)
    }
}

/// Errors returned by job operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobError {
    /// [`JobSystem::new`] was called with zero workers.
    ZeroWorkers,
    /// More than [`MAX_WORKERS`] workers were requested, or the OS refused to
    /// spawn a worker thread.
    TooManyWorkers,
    /// The system is closed and no longer accepts submissions.
    Shutdown,
    /// The job was cancelled before it finished.
    Cancelled,
    /// The job closure panicked; the string carries its message.
    Panicked(String),
    /// [`JobHandle::wait_timeout`] reached its deadline before the job finished.
    Timeout,
    /// The result is unavailable because it was already taken.
    ChannelClosed,
}

impl fmt::Display for JobError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroWorkers => f.write_str("job system requires at least one worker"),
            Self::TooManyWorkers => f.write_str("too many workers requested"),
            Self::Shutdown => f.write_str("job system is shut down"),
            Self::Cancelled => f.write_str("job was cancelled"),
            Self::Panicked(message) => write!(f, "job panicked: {message}"),
            Self::Timeout => f.write_str("timed out waiting for job result"),
            Self::ChannelClosed => f.write_str("job result has already been taken"),
        }
    }
}

impl Error for JobError {}

/// Fixed-size pool of named worker threads.
///
/// The system is `Send + Sync`: share it behind an `Arc` (or a scoped borrow)
/// to submit from several threads. Dropping the system performs the same
/// graceful close and join as [`JobSystem::shutdown`]. Neither operation can
/// force-kill running work; both wait for running closures to return.
pub struct JobSystem {
    shared: Arc<SystemShared>,
    workers: Vec<Worker>,
}

impl JobSystem {
    /// Creates a system with `workers` named worker threads.
    ///
    /// `workers` must be in `1..=MAX_WORKERS`.
    pub fn new(workers: usize) -> Result<Self, JobError> {
        if workers == 0 {
            return Err(JobError::ZeroWorkers);
        }
        if workers > MAX_WORKERS {
            return Err(JobError::TooManyWorkers);
        }

        let shared = Arc::new(SystemShared::new());
        let mut spawned = Vec::with_capacity(workers);
        for index in 0..workers {
            let worker_shared = Arc::clone(&shared);
            let builder = thread::Builder::new().name(format!("trit-jobs-{index}"));
            match builder.spawn(move || worker_loop(worker_shared)) {
                Ok(handle) => spawned.push(Worker {
                    id: handle.thread().id(),
                    handle,
                }),
                Err(_) => {
                    let drained = close_queue(&shared);
                    drop(drained);
                    join_workers(&mut spawned);
                    return Err(JobError::TooManyWorkers);
                }
            }
        }

        Ok(Self {
            shared,
            workers: spawned,
        })
    }

    /// Returns the number of worker threads.
    pub fn workers(&self) -> usize {
        self.workers.len()
    }

    /// Returns the exact number of queued jobs that have not started yet.
    ///
    /// Running jobs are excluded, and a job cancelled while queued disappears
    /// from the count immediately.
    pub fn queued(&self) -> usize {
        lock(&self.shared.queue).jobs.len()
    }

    /// Returns the total number of jobs accepted since creation.
    ///
    /// Rejected submissions are not counted.
    pub fn submitted(&self) -> u64 {
        lock(&self.shared.queue).submitted
    }

    /// Submits `work` for execution on a worker thread.
    ///
    /// The closure must be `Send + 'static`; it does not need to be
    /// `UnwindSafe`. Jobs run in no guaranteed completion order. If the handle
    /// is dropped, the closure still runs and its result is discarded. A panic
    /// in the closure becomes [`JobError::Panicked`] and does not kill the
    /// worker.
    pub fn submit<T, F>(&self, work: F) -> Result<JobHandle<T>, JobError>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        let core = Arc::new(JobCore::<T>::new());
        let control = Arc::clone(&core) as Arc<dyn JobControl + Send + Sync>;
        let run_core = Arc::clone(&core);
        let run: Box<dyn FnOnce() + Send> = Box::new(move || {
            let outcome = catch_unwind(AssertUnwindSafe(work));
            let result = match outcome {
                Ok(value) => Ok(value),
                Err(payload) => Err(JobError::Panicked(panic_message(&*payload))),
            };
            run_core.finish(result);
        });

        let mut queue = lock(&self.shared.queue);
        if queue.shutdown {
            drop(queue);
            return Err(JobError::Shutdown);
        }
        let id = JobId(queue.next_id);
        queue.next_id += 1;
        queue.submitted += 1;
        queue.jobs.push_back(JobEntry { id, control, run });
        drop(queue);
        self.shared.available.notify_one();

        Ok(JobHandle {
            id,
            core,
            system: Arc::clone(&self.shared),
        })
    }

    /// Closes the system and waits for its worker threads to exit.
    ///
    /// New submissions are rejected, queued jobs are cancelled with
    /// [`JobError::Cancelled`] without running, and running jobs are allowed to
    /// finish. This blocks until every running job has returned and every
    /// worker has been joined; it is not a force-kill.
    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        let drained = close_queue(&self.shared);
        drop(drained);
        join_workers(&mut self.workers);
    }
}

impl fmt::Debug for JobSystem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JobSystem")
            .field("workers", &self.workers())
            .field("queued", &self.queued())
            .field("submitted", &self.submitted())
            .finish()
    }
}

impl Drop for JobSystem {
    fn drop(&mut self) {
        self.stop();
    }
}

/// One-shot handle to a submitted job.
///
/// The handle is `Send` when `T: Send` and is deliberately not `Clone`. Its
/// result is stored until taken; reading it once consumes it.
pub struct JobHandle<T> {
    id: JobId,
    core: Arc<JobCore<T>>,
    system: Arc<SystemShared>,
}

impl<T> JobHandle<T> {
    /// Returns this job's id.
    pub fn id(&self) -> JobId {
        self.id
    }

    /// Returns the result if it is ready and has not been taken yet.
    ///
    /// Returns `None` while the job is unfinished, and also `None` on every
    /// call after the result has been taken (whether by this method or by
    /// [`wait_timeout`](Self::wait_timeout)).
    pub fn try_take(&mut self) -> Option<Result<T, JobError>> {
        lock(&self.core.state).outcome.take()
    }

    /// Waits up to `timeout` for the result and takes it if available.
    ///
    /// On [`JobError::Timeout`] the result is left untouched, so a later
    /// `try_take` or `wait_timeout` can still take it. Once the result has been
    /// taken, further calls return [`JobError::ChannelClosed`]. A zero timeout
    /// only polls. Spurious wakeups do not cut the wait short.
    pub fn wait_timeout(&mut self, timeout: Duration) -> Result<T, JobError> {
        let deadline = Instant::now().checked_add(timeout);
        let mut state = lock(&self.core.state);
        loop {
            if let Some(result) = state.outcome.take() {
                return result;
            }
            if state.phase == Phase::Finished {
                return Err(JobError::ChannelClosed);
            }
            let Some(deadline) = deadline else {
                state = self
                    .core
                    .done
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                continue;
            };
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(JobError::Timeout);
            };
            if remaining.is_zero() {
                return Err(JobError::Timeout);
            }
            let (guard, _) = self
                .core
                .done
                .wait_timeout(state, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = guard;
        }
    }

    /// Requests cooperative cancellation and reports whether the job was still
    /// pending.
    ///
    /// A queued job is removed immediately, its closure never runs, and its
    /// stored result is `Err(Cancelled)`. A running job cannot be preempted:
    /// this only marks it, side effects may still happen, and when the closure
    /// returns its result becomes `Err(Cancelled)` even if it produced a value
    /// or panicked. Returns `false` once the job has finished, whether or not
    /// its result was taken.
    pub fn cancel(&mut self) -> bool {
        let (entry, cancelled) = {
            let mut queue = lock(&self.system.queue);
            if let Some(index) = queue.jobs.iter().position(|entry| entry.id == self.id) {
                match queue.jobs.remove(index) {
                    Some(entry) => {
                        let cancelled = entry.control.cancel_while_queued();
                        (Some(entry), cancelled)
                    }
                    None => (None, false),
                }
            } else {
                (None, false)
            }
        };
        if let Some(entry) = entry {
            drop(entry);
            return cancelled;
        }
        self.core.cancel_while_running()
    }
}

impl<T> fmt::Debug for JobHandle<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JobHandle")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

struct Worker {
    id: ThreadId,
    handle: JoinHandle<()>,
}

struct SystemShared {
    queue: Mutex<QueueState>,
    available: Condvar,
}

impl SystemShared {
    fn new() -> Self {
        Self {
            queue: Mutex::new(QueueState {
                jobs: VecDeque::new(),
                shutdown: false,
                next_id: 1,
                submitted: 0,
            }),
            available: Condvar::new(),
        }
    }
}

struct QueueState {
    jobs: VecDeque<JobEntry>,
    shutdown: bool,
    next_id: u64,
    submitted: u64,
}

struct JobEntry {
    id: JobId,
    control: Arc<dyn JobControl + Send + Sync>,
    run: Box<dyn FnOnce() + Send>,
}

trait JobControl {
    fn begin_run(&self) -> bool;
    fn cancel_while_queued(&self) -> bool;
    fn cancel_while_running(&self) -> bool;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Queued,
    Running,
    Finished,
}

struct JobState<T> {
    phase: Phase,
    cancel_requested: bool,
    outcome: Option<Result<T, JobError>>,
}

struct JobCore<T> {
    state: Mutex<JobState<T>>,
    done: Condvar,
}

impl<T> JobCore<T> {
    fn new() -> Self {
        Self {
            state: Mutex::new(JobState {
                phase: Phase::Queued,
                cancel_requested: false,
                outcome: None,
            }),
            done: Condvar::new(),
        }
    }

    fn finish(&self, result: Result<T, JobError>) {
        let mut state = lock(&self.state);
        state.phase = Phase::Finished;
        let discarded = if state.cancel_requested {
            state.outcome = Some(Err(JobError::Cancelled));
            Some(result)
        } else {
            state.outcome = Some(result);
            None
        };
        self.done.notify_all();
        drop(state);
        drop(discarded);
    }
}

impl<T> JobControl for JobCore<T> {
    fn begin_run(&self) -> bool {
        let mut state = lock(&self.state);
        if state.phase == Phase::Queued {
            state.phase = Phase::Running;
            true
        } else {
            false
        }
    }

    fn cancel_while_queued(&self) -> bool {
        let mut state = lock(&self.state);
        if state.phase != Phase::Queued {
            return false;
        }
        state.phase = Phase::Finished;
        state.outcome = Some(Err(JobError::Cancelled));
        self.done.notify_all();
        true
    }

    fn cancel_while_running(&self) -> bool {
        let mut state = lock(&self.state);
        if state.phase == Phase::Running {
            state.cancel_requested = true;
            true
        } else {
            false
        }
    }
}

fn worker_loop(shared: Arc<SystemShared>) {
    loop {
        let next = {
            let mut queue = lock(&shared.queue);
            loop {
                if let Some(entry) = queue.jobs.pop_front() {
                    let started = entry.control.begin_run();
                    break Some((entry, started));
                }
                if queue.shutdown {
                    break None;
                }
                queue = shared
                    .available
                    .wait(queue)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        };
        match next {
            None => return,
            Some((entry, true)) => (entry.run)(),
            Some((entry, false)) => drop(entry),
        }
    }
}

fn close_queue(shared: &SystemShared) -> Vec<JobEntry> {
    let mut drained = Vec::new();
    {
        let mut queue = lock(&shared.queue);
        queue.shutdown = true;
        drained.reserve(queue.jobs.len());
        while let Some(entry) = queue.jobs.pop_front() {
            entry.control.cancel_while_queued();
            drained.push(entry);
        }
    }
    shared.available.notify_all();
    drained
}

fn join_workers(workers: &mut Vec<Worker>) {
    let current = thread::current().id();
    for worker in workers.drain(..) {
        if worker.id == current {
            drop(worker.handle);
        } else {
            let _ = worker.handle.join();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&'static str>() {
        (*text).to_owned()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_queue_rejects_submissions() {
        let mut system = JobSystem::new(1).unwrap();
        system.stop();
        assert_eq!(system.queued(), 0);
        assert_eq!(system.submit(|| 1u32).unwrap_err(), JobError::Shutdown);
        assert_eq!(system.submitted(), 0);
    }
}
