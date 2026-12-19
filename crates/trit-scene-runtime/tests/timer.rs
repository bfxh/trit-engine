//! Integration tests for one-shot and repeating `Timer`s.

use trit_scene_runtime::{Timer, TimerError};

#[test]
fn once_timer_finishes_once_clamps_and_ignores_further_ticks() {
    let mut timer = Timer::once(100).unwrap();
    assert_eq!(timer.duration_ns(), 100);
    assert!(!timer.is_repeating());
    assert!(!timer.is_finished());
    assert!(!timer.is_paused());
    assert_eq!(timer.elapsed_ns(), 0);
    assert_eq!(timer.total_elapsed_ns(), 0);
    assert_eq!(timer.times_finished(), 0);
    assert_eq!(timer.remaining_ns(), 100);

    assert_eq!(timer.tick(0), 0);
    assert_eq!(timer.elapsed_ns(), 0);
    assert_eq!(timer.total_elapsed_ns(), 0);

    assert_eq!(timer.tick(40), 0);
    assert_eq!(timer.elapsed_ns(), 40);
    assert_eq!(timer.remaining_ns(), 60);
    assert_eq!(timer.total_elapsed_ns(), 40);
    assert_eq!(timer.times_finished(), 0);
    assert!(!timer.is_finished());

    assert_eq!(timer.tick(70), 1);
    assert!(timer.is_finished());
    assert_eq!(timer.elapsed_ns(), 100);
    assert_eq!(timer.remaining_ns(), 0);
    assert_eq!(timer.total_elapsed_ns(), 110);
    assert_eq!(timer.times_finished(), 1);

    assert_eq!(timer.tick(1_000), 0);
    assert_eq!(timer.elapsed_ns(), 100);
    assert_eq!(timer.remaining_ns(), 0);
    assert_eq!(timer.total_elapsed_ns(), 110);
    assert_eq!(timer.times_finished(), 1);
}

#[test]
fn once_timer_exact_boundary_and_reset() {
    let mut timer = Timer::once(10).unwrap();
    assert_eq!(timer.tick(9), 0);
    assert_eq!(timer.elapsed_ns(), 9);
    assert_eq!(timer.remaining_ns(), 1);
    assert!(!timer.is_finished());
    assert_eq!(timer.tick(1), 1);
    assert!(timer.is_finished());
    assert_eq!(timer.elapsed_ns(), 10);
    assert_eq!(timer.remaining_ns(), 0);
    assert_eq!(timer.times_finished(), 1);
    assert_eq!(timer.tick(1), 0);

    timer.reset();
    assert!(!timer.is_finished());
    assert!(!timer.is_paused());
    assert_eq!(timer.elapsed_ns(), 0);
    assert_eq!(timer.total_elapsed_ns(), 0);
    assert_eq!(timer.times_finished(), 0);
    assert_eq!(timer.remaining_ns(), 10);
    assert_eq!(timer.duration_ns(), 10);
    assert!(!timer.is_repeating());
    assert_eq!(timer.tick(10), 1);
    assert_eq!(timer.times_finished(), 1);
}

#[test]
fn repeating_timer_handles_large_dt_and_accumulates_remainders() {
    let mut timer = Timer::repeating(100).unwrap();
    assert!(timer.is_repeating());
    assert!(!timer.is_finished());
    assert_eq!(timer.remaining_ns(), 100);

    assert_eq!(timer.tick(250), 2);
    assert_eq!(timer.elapsed_ns(), 50);
    assert_eq!(timer.remaining_ns(), 50);
    assert_eq!(timer.total_elapsed_ns(), 250);
    assert_eq!(timer.times_finished(), 2);
    assert!(!timer.is_finished());

    assert_eq!(timer.tick(50), 1);
    assert_eq!(timer.elapsed_ns(), 0);
    assert_eq!(timer.remaining_ns(), 100);
    assert_eq!(timer.total_elapsed_ns(), 300);
    assert_eq!(timer.times_finished(), 3);

    assert_eq!(timer.tick(1_000), 10);
    assert_eq!(timer.elapsed_ns(), 0);
    assert_eq!(timer.remaining_ns(), 100);
    assert_eq!(timer.times_finished(), 13);
    assert_eq!(timer.total_elapsed_ns(), 1_300);
    assert!(!timer.is_finished());

    assert_eq!(timer.tick(1_234), 12);
    assert_eq!(timer.elapsed_ns(), 34);
    assert_eq!(timer.remaining_ns(), 66);
    assert_eq!(timer.times_finished(), 25);
    assert_eq!(timer.total_elapsed_ns(), 2_534);
}

#[test]
fn repeating_timer_with_small_ticks() {
    let mut timer = Timer::repeating(10).unwrap();
    for _ in 0..9 {
        assert_eq!(timer.tick(1), 0);
    }
    assert_eq!(timer.elapsed_ns(), 9);
    assert_eq!(timer.remaining_ns(), 1);
    assert_eq!(timer.total_elapsed_ns(), 9);
    assert_eq!(timer.times_finished(), 0);

    assert_eq!(timer.tick(1), 1);
    assert_eq!(timer.elapsed_ns(), 0);
    assert_eq!(timer.remaining_ns(), 10);
    assert_eq!(timer.total_elapsed_ns(), 10);
    assert_eq!(timer.times_finished(), 1);

    assert_eq!(timer.tick(0), 0);
    assert_eq!(timer.total_elapsed_ns(), 10);

    assert_eq!(timer.tick(25), 2);
    assert_eq!(timer.elapsed_ns(), 5);
    assert_eq!(timer.remaining_ns(), 5);
    assert_eq!(timer.total_elapsed_ns(), 35);
    assert_eq!(timer.times_finished(), 3);
    assert!(!timer.is_finished());
}

#[test]
fn timer_pause_resume_and_reset() {
    let mut timer = Timer::repeating(100).unwrap();
    assert_eq!(timer.tick(30), 0);
    timer.pause();
    assert!(timer.is_paused());
    timer.pause();
    assert!(timer.is_paused());
    assert_eq!(timer.tick(1_000), 0);
    assert_eq!(timer.elapsed_ns(), 30);
    assert_eq!(timer.total_elapsed_ns(), 30);
    assert_eq!(timer.times_finished(), 0);

    timer.resume();
    assert!(!timer.is_paused());
    timer.resume();
    assert!(!timer.is_paused());
    assert_eq!(timer.tick(20), 0);
    assert_eq!(timer.elapsed_ns(), 50);
    assert_eq!(timer.total_elapsed_ns(), 50);

    timer.pause();
    timer.reset();
    assert!(!timer.is_paused());
    assert!(!timer.is_finished());
    assert_eq!(timer.elapsed_ns(), 0);
    assert_eq!(timer.total_elapsed_ns(), 0);
    assert_eq!(timer.times_finished(), 0);
    assert_eq!(timer.duration_ns(), 100);
    assert!(timer.is_repeating());
    assert_eq!(timer.tick(100), 1);

    let mut once = Timer::once(50).unwrap();
    assert_eq!(once.tick(20), 0);
    once.pause();
    assert_eq!(once.tick(100), 0);
    assert!(!once.is_finished());
    assert_eq!(once.total_elapsed_ns(), 20);
    once.resume();
    assert_eq!(once.tick(30), 1);
    assert!(once.is_finished());
    once.pause();
    once.reset();
    assert!(!once.is_paused());
    assert!(!once.is_finished());
    assert_eq!(once.tick(50), 1);
    assert_eq!(once.times_finished(), 1);
}

#[test]
fn timer_zero_duration_is_rejected() {
    assert_eq!(Timer::new(0, false).unwrap_err(), TimerError::ZeroDuration);
    assert_eq!(Timer::new(0, true).unwrap_err(), TimerError::ZeroDuration);
    assert_eq!(Timer::once(0).unwrap_err(), TimerError::ZeroDuration);
    assert_eq!(Timer::repeating(0).unwrap_err(), TimerError::ZeroDuration);
    let error = Timer::once(0).unwrap_err();
    assert_eq!(
        error.to_string(),
        "timer duration must be greater than zero"
    );
    let boxed: Box<dyn std::error::Error> = Box::new(error);
    assert!(boxed.to_string().contains("duration"));
    assert_eq!(Timer::once(1).unwrap().duration_ns(), 1);
}

#[test]
fn timer_large_durations_saturate_without_overflow() {
    let mut fast = Timer::repeating(1).unwrap();
    assert_eq!(fast.tick(u64::MAX), u32::MAX);
    assert_eq!(fast.times_finished(), u64::MAX);
    assert_eq!(fast.elapsed_ns(), 0);
    assert_eq!(fast.total_elapsed_ns(), u64::MAX);
    assert_eq!(fast.tick(1), 1);
    assert_eq!(fast.times_finished(), u64::MAX);
    assert_eq!(fast.total_elapsed_ns(), u64::MAX);
    assert_eq!(fast.elapsed_ns(), 0);
    assert!(!fast.is_finished());

    let mut once = Timer::once(u64::MAX).unwrap();
    assert_eq!(once.tick(u64::MAX - 10), 0);
    assert_eq!(once.elapsed_ns(), u64::MAX - 10);
    assert_eq!(once.remaining_ns(), 10);
    assert_eq!(once.tick(20), 1);
    assert!(once.is_finished());
    assert_eq!(once.elapsed_ns(), u64::MAX);
    assert_eq!(once.remaining_ns(), 0);
    assert_eq!(once.total_elapsed_ns(), u64::MAX);
    assert_eq!(once.times_finished(), 1);
    assert_eq!(once.tick(1), 0);

    let mut huge = Timer::repeating(u64::MAX).unwrap();
    assert_eq!(huge.tick(u64::MAX), 1);
    assert_eq!(huge.elapsed_ns(), 0);
    assert_eq!(huge.times_finished(), 1);
    assert_eq!(huge.tick(u64::MAX), 1);
    assert_eq!(huge.times_finished(), 2);
    assert_eq!(huge.total_elapsed_ns(), u64::MAX);

    let mut original = Timer::repeating(50).unwrap();
    let clone = original.clone();
    assert_eq!(original, clone);
    assert_eq!(original.tick(10), 0);
    assert_ne!(original, clone);
    assert_eq!(clone.elapsed_ns(), 0);
    assert_eq!(clone.total_elapsed_ns(), 0);
}
