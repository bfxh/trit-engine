use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Barrier};
use std::thread;
use std::time::Duration;

use trit_jobs::{JobError, JobHandle, JobSystem, MAX_WORKERS};

const WAIT: Duration = Duration::from_secs(5);

thread_local! {
    static WORKER_EXIT_SENDER: RefCell<Option<mpsc::Sender<()>>> = const { RefCell::new(None) };
}

fn assert_send<T: Send>() {}
fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn workers_are_validated() {
    assert_eq!(JobSystem::new(0).unwrap_err(), JobError::ZeroWorkers);
    assert_eq!(
        JobSystem::new(MAX_WORKERS + 1).unwrap_err(),
        JobError::TooManyWorkers
    );
    assert_eq!(
        JobSystem::new(usize::MAX).unwrap_err(),
        JobError::TooManyWorkers
    );

    let one = JobSystem::new(1).unwrap();
    assert_eq!(one.workers(), 1);
    assert_eq!(one.queued(), 0);
    assert_eq!(one.submitted(), 0);

    let two = JobSystem::new(2).unwrap();
    assert_eq!(two.workers(), 2);
}

#[test]
fn system_and_handles_are_send() {
    assert_send_sync::<JobSystem>();
    assert_send::<JobHandle<u32>>();
    assert_send::<JobHandle<Vec<String>>>();
    assert_send_sync::<JobError>();
}

#[test]
fn job_ids_increase_and_submitted_counts() {
    let system = JobSystem::new(1).unwrap();
    let mut first = system.submit(|| 10).unwrap();
    let mut second = system.submit(|| 20).unwrap();
    let mut third = system.submit(|| 30).unwrap();

    assert_eq!(first.id().get(), 1);
    assert_eq!(second.id().get(), 2);
    assert_eq!(third.id().get(), 3);
    assert!(first.id() < second.id());
    assert_eq!(first.id().to_string(), "1");
    assert_eq!(system.submitted(), 3);

    assert_eq!(first.wait_timeout(WAIT), Ok(10));
    assert_eq!(second.wait_timeout(WAIT), Ok(20));
    assert_eq!(third.wait_timeout(WAIT), Ok(30));

    let mut fourth = system.submit(|| 40).unwrap();
    assert_eq!(fourth.id().get(), 4);
    assert_eq!(system.submitted(), 4);
    assert_eq!(fourth.wait_timeout(WAIT), Ok(40));
    assert_eq!(system.queued(), 0);
}

#[test]
fn jobs_run_in_parallel_behind_barrier() {
    const N: usize = 4;
    let system = JobSystem::new(N).unwrap();
    let barrier = Arc::new(Barrier::new(N));
    let mut handles = Vec::new();
    for index in 0..N {
        let barrier = Arc::clone(&barrier);
        handles.push(
            system
                .submit(move || {
                    barrier.wait();
                    index
                })
                .unwrap(),
        );
    }

    let mut results = Vec::new();
    for handle in &mut handles {
        results.push(handle.wait_timeout(WAIT).unwrap());
    }
    results.sort_unstable();
    assert_eq!(results, vec![0, 1, 2, 3]);
    assert_eq!(system.queued(), 0);
}

#[test]
fn shared_system_accepts_multiple_producers() {
    const PRODUCERS: usize = 4;
    const PER_PRODUCER: usize = 25;
    let system = Arc::new(JobSystem::new(2).unwrap());
    let start = Arc::new(Barrier::new(PRODUCERS));

    let mut producers = Vec::new();
    for producer in 0..PRODUCERS {
        let system = Arc::clone(&system);
        let start = Arc::clone(&start);
        producers.push(thread::spawn(move || {
            start.wait();
            let mut handles = Vec::with_capacity(PER_PRODUCER);
            for item in 0..PER_PRODUCER {
                handles.push(system.submit(move || (producer, item)).unwrap());
            }
            handles
        }));
    }

    let mut handles = Vec::new();
    for producer in producers {
        handles.extend(producer.join().unwrap());
    }

    let mut ids = HashSet::new();
    let mut results = Vec::new();
    for handle in &mut handles {
        assert!(ids.insert(handle.id()));
        results.push(handle.wait_timeout(WAIT).unwrap());
    }
    results.sort_unstable();
    let expected: Vec<_> = (0..PRODUCERS)
        .flat_map(|producer| (0..PER_PRODUCER).map(move |item| (producer, item)))
        .collect();

    assert_eq!(results, expected);
    assert_eq!(ids.len(), PRODUCERS * PER_PRODUCER);
    assert_eq!(system.submitted(), (PRODUCERS * PER_PRODUCER) as u64);
    assert_eq!(system.queued(), 0);
}

#[test]
fn later_submission_can_finish_first() {
    let system = JobSystem::new(2).unwrap();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let mut first = system
        .submit(move || {
            release_rx.recv().unwrap();
            1
        })
        .unwrap();
    let mut second = system.submit(|| 2).unwrap();

    assert_eq!(second.wait_timeout(WAIT), Ok(2));
    assert!(first.try_take().is_none());

    release_tx.send(()).unwrap();
    assert_eq!(first.wait_timeout(WAIT), Ok(1));
}

#[test]
fn try_take_is_none_until_complete_and_only_once() {
    let system = JobSystem::new(1).unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let mut gated = system
        .submit(move || {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            11
        })
        .unwrap();

    started_rx.recv_timeout(WAIT).unwrap();
    assert!(gated.try_take().is_none());
    assert!(gated.try_take().is_none());
    assert_eq!(gated.wait_timeout(Duration::ZERO), Err(JobError::Timeout));

    release_tx.send(()).unwrap();
    // With one worker, the fence runs only after `gated` has posted its result.
    let mut fence = system.submit(|| 22).unwrap();
    assert_eq!(fence.wait_timeout(WAIT), Ok(22));

    assert!(!gated.cancel());
    assert_eq!(gated.try_take(), Some(Ok(11)));
    assert!(gated.try_take().is_none());
    assert_eq!(gated.wait_timeout(WAIT), Err(JobError::ChannelClosed));
    assert!(!gated.cancel());
}

#[test]
fn wait_timeout_keeps_result_after_timeout() {
    let system = JobSystem::new(1).unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let mut handle = system
        .submit(move || {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            7
        })
        .unwrap();

    started_rx.recv_timeout(WAIT).unwrap();
    assert_eq!(
        handle.wait_timeout(Duration::from_millis(10)),
        Err(JobError::Timeout)
    );
    assert_eq!(
        handle.wait_timeout(Duration::from_millis(10)),
        Err(JobError::Timeout)
    );
    assert!(handle.try_take().is_none());

    release_tx.send(()).unwrap();
    assert_eq!(handle.wait_timeout(WAIT), Ok(7));
    assert!(handle.try_take().is_none());
    assert_eq!(handle.wait_timeout(WAIT), Err(JobError::ChannelClosed));
}

#[test]
fn cancel_queued_job_removes_it_without_running() {
    let system = JobSystem::new(1).unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let mut running = system
        .submit(move || {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            1
        })
        .unwrap();
    let ran = Arc::new(AtomicBool::new(false));
    let ran_in_job = Arc::clone(&ran);
    let mut queued = system
        .submit(move || {
            ran_in_job.store(true, Ordering::SeqCst);
            2
        })
        .unwrap();

    started_rx.recv_timeout(WAIT).unwrap();
    assert_eq!(system.queued(), 1);
    assert!(queued.cancel());
    assert_eq!(system.queued(), 0);
    assert!(!queued.cancel());
    assert_eq!(queued.try_take(), Some(Err(JobError::Cancelled)));
    assert!(queued.try_take().is_none());
    assert!(!ran.load(Ordering::SeqCst));

    release_tx.send(()).unwrap();
    assert_eq!(running.wait_timeout(WAIT), Ok(1));
    assert!(!ran.load(Ordering::SeqCst));

    let mut after = system.submit(|| 3).unwrap();
    assert_eq!(after.wait_timeout(WAIT), Ok(3));
}

#[test]
fn cancel_running_job_is_cooperative_and_keeps_side_effects() {
    let system = JobSystem::new(1).unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let side_effect = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&side_effect);
    let mut handle = system
        .submit(move || {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            flag.store(true, Ordering::SeqCst);
            99
        })
        .unwrap();

    started_rx.recv_timeout(WAIT).unwrap();
    assert_eq!(system.queued(), 0);
    assert!(handle.cancel());
    assert!(handle.try_take().is_none());

    release_tx.send(()).unwrap();
    assert_eq!(handle.wait_timeout(WAIT), Err(JobError::Cancelled));
    assert!(side_effect.load(Ordering::SeqCst));
    assert!(!handle.cancel());

    let mut next = system.submit(|| 5).unwrap();
    assert_eq!(next.wait_timeout(WAIT), Ok(5));
}

#[test]
fn panics_are_isolated_and_worker_survives() {
    let system = JobSystem::new(1).unwrap();

    let mut literal = system
        .submit(|| -> i32 {
            panic!("static boom");
        })
        .unwrap();
    assert_eq!(
        literal.wait_timeout(WAIT),
        Err(JobError::Panicked("static boom".to_owned()))
    );

    let text = String::from("formatted boom");
    let mut formatted = system
        .submit(move || -> i32 {
            panic!("{}", text);
        })
        .unwrap();
    assert_eq!(
        formatted.wait_timeout(WAIT),
        Err(JobError::Panicked("formatted boom".to_owned()))
    );

    let mut other = system
        .submit(|| -> i32 {
            std::panic::panic_any(17u32);
        })
        .unwrap();
    assert_eq!(
        other.wait_timeout(WAIT),
        Err(JobError::Panicked("non-string panic payload".to_owned()))
    );

    let mut ok = system.submit(|| 42).unwrap();
    assert_eq!(ok.wait_timeout(WAIT), Ok(42));

    // A `Send` closure that is not `UnwindSafe` (it holds a unique borrow).
    let slot: &'static mut i32 = Box::leak(Box::new(1));
    let mut unique = system
        .submit(move || {
            *slot += 4;
            *slot
        })
        .unwrap();
    assert_eq!(unique.wait_timeout(WAIT), Ok(5));
    assert_eq!(system.workers(), 1);
}

#[test]
fn shutdown_cancels_queued_running_finishes_and_joins() {
    let system = JobSystem::new(1).unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let mut running = system
        .submit(move || {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            10
        })
        .unwrap();
    let ran = Arc::new(AtomicBool::new(false));
    let ran_in_job = Arc::clone(&ran);
    let mut queued = system
        .submit(move || {
            ran_in_job.store(true, Ordering::SeqCst);
            20
        })
        .unwrap();

    started_rx.recv_timeout(WAIT).unwrap();
    assert_eq!(system.queued(), 1);
    let stopper = thread::spawn(move || system.shutdown());

    assert_eq!(queued.wait_timeout(WAIT), Err(JobError::Cancelled));
    assert!(!stopper.is_finished());
    assert!(!ran.load(Ordering::SeqCst));

    release_tx.send(()).unwrap();
    assert_eq!(running.wait_timeout(WAIT), Ok(10));
    stopper.join().unwrap();
    assert!(!ran.load(Ordering::SeqCst));
}

#[test]
fn drop_cancels_queued_running_finishes_and_joins() {
    let system = JobSystem::new(1).unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let mut running = system
        .submit(move || {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            10
        })
        .unwrap();
    let ran = Arc::new(AtomicBool::new(false));
    let ran_in_job = Arc::clone(&ran);
    let mut queued = system
        .submit(move || {
            ran_in_job.store(true, Ordering::SeqCst);
            20
        })
        .unwrap();

    started_rx.recv_timeout(WAIT).unwrap();
    assert_eq!(system.queued(), 1);
    let dropper = thread::spawn(move || drop(system));

    assert_eq!(queued.wait_timeout(WAIT), Err(JobError::Cancelled));
    assert!(!dropper.is_finished());
    assert!(!ran.load(Ordering::SeqCst));

    release_tx.send(()).unwrap();
    assert_eq!(running.wait_timeout(WAIT), Ok(10));
    dropper.join().unwrap();
    assert!(!ran.load(Ordering::SeqCst));
}

#[test]
fn drop_joins_idle_workers() {
    let (tx, rx) = mpsc::channel::<()>();
    let system = JobSystem::new(1).unwrap();
    let mut handle = system
        .submit(move || {
            WORKER_EXIT_SENDER.with(|slot| {
                *slot.borrow_mut() = Some(tx);
            });
        })
        .unwrap();
    assert_eq!(handle.wait_timeout(WAIT), Ok(()));

    drop(system);
    // The worker's TLS destructor drops the last sender only when the thread exits.
    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}

#[test]
fn dropping_handle_still_runs_and_discards_result() {
    struct DropProbe(Arc<AtomicUsize>);
    impl Drop for DropProbe {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    let system = JobSystem::new(1).unwrap();
    let drops = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = mpsc::channel::<()>();
    let probe = Arc::clone(&drops);
    let handle = system
        .submit(move || {
            tx.send(()).unwrap();
            DropProbe(probe)
        })
        .unwrap();
    drop(handle);
    rx.recv_timeout(WAIT).unwrap();

    // The fence starts only after the first job's result was discarded.
    let mut fence = system.submit(|| 5).unwrap();
    assert_eq!(fence.wait_timeout(WAIT), Ok(5));
    assert_eq!(drops.load(Ordering::SeqCst), 1);

    let (tx, rx) = mpsc::channel::<()>();
    let handle = system
        .submit(move || -> i32 {
            tx.send(()).unwrap();
            panic!("discarded panic");
        })
        .unwrap();
    drop(handle);
    rx.recv_timeout(WAIT).unwrap();
    let mut fence = system.submit(|| 6).unwrap();
    assert_eq!(fence.wait_timeout(WAIT), Ok(6));
}
