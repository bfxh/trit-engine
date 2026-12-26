//! `tests` for `sim.rs`, split out in round 106: same tests,
//! same module path, the production file stays readable.

use super::*;

const STEP_120: u64 = 8_333_333;

/// 216 m/s at 120 Hz = 1 800 mm of ask per step.
fn fast() -> [i64; 3] {
    [216_000, 0, 0]
}

fn wall(x: i64) -> Aabb {
    Aabb::new([x, 0, -1_500], [x + 500, 2_000, 1_500])
}

#[test]
fn a_space_stops_its_own_bodies_at_the_skin() {
    let mut sim = Sim::new(2_000);
    sim.space_mut(7).add_static(wall(3_000));
    sim.space_mut(7)
        .add_body(1, Aabb::cube([0, 500, 0], 150), fast());

    for _ in 0..4 {
        sim.step(STEP_120);
    }
    let mover = sim.space(7).expect("space").mover(1).expect("mover");
    assert_eq!(mover.body().max[0], 3_000 - SKIN_MM);
    // M1.60: the wall took the velocity too, so the body stops asking.
    assert_eq!(mover.velocity(), [0, 0, 0]);
    assert!(!mover.was_blocked(), "nothing left to ask for");
    assert_eq!(mover.last().pushed_mm, 0);
}

#[test]
fn a_wall_in_one_space_never_touches_a_body_in_another() {
    let mut sim = Sim::new(2_000);
    sim.space_mut(1).add_static(wall(3_000));
    // Same numbers, different space: nothing in its way.
    sim.space_mut(2)
        .add_body(1, Aabb::cube([0, 500, 0], 150), fast());

    for _ in 0..4 {
        sim.step(STEP_120);
    }
    assert!(
        sim.space(1).expect("space 1").mover(1).is_none(),
        "space 1 has no bodies"
    );
    let free = sim.space(2).expect("space 2").mover(1).expect("mover");
    assert_eq!(free.body().center()[0], 4 * 1_800);
    assert!(!free.was_blocked());
}

#[test]
fn the_grid_is_rebuilt_for_edits_not_for_ticks() {
    let mut sim = Sim::new(2_000);
    sim.space_mut(3).add_static(wall(3_000));
    sim.space_mut(3)
        .add_body(1, Aabb::cube([0, 500, 0], 150), fast());

    sim.step(STEP_120);
    assert_eq!(sim.space(3).expect("space").rebuilds(), 1);
    for _ in 0..10 {
        sim.step(STEP_120);
    }
    assert_eq!(
        sim.space(3).expect("space").rebuilds(),
        1,
        "ten steps, one rebuild"
    );

    sim.space_mut(3).add_static(wall(9_000));
    sim.step(STEP_120);
    assert_eq!(sim.space(3).expect("space").rebuilds(), 2);
}

#[test]
fn the_same_wall_time_moves_the_same_distance_at_60_and_120_hz() {
    let mut fast_hz = Sim::new(2_000);
    fast_hz
        .space_mut(0)
        .add_body(1, Aabb::cube([0, 500, 0], 150), [120_000, 0, 0]);
    for _ in 0..120 {
        fast_hz.step(STEP_120);
    }
    let mut slow_hz = Sim::new(2_000);
    slow_hz
        .space_mut(0)
        .add_body(1, Aabb::cube([0, 500, 0], 150), [120_000, 0, 0]);
    for _ in 0..60 {
        slow_hz.step(STEP_120 * 2);
    }
    let a = fast_hz.space(0).expect("a").mover(1).expect("a").body();
    let b = slow_hz.space(0).expect("b").mover(1).expect("b").body();
    assert!(
        (a.center()[0] - b.center()[0]).abs() <= 1,
        "{} vs {}",
        a.center()[0],
        b.center()[0]
    );
}

#[test]
fn spawn_overlap_is_separated_by_the_backstop() {
    // The sweep cannot help: both bodies are inside each other before the
    // step and neither moves, so there is no time of impact to find.
    let mut sim = Sim::new(2_000);
    sim.space_mut(1)
        .add_body(1, Aabb::cube([0, 500, 0], 150), [0, 0, 0])
        .add_body(2, Aabb::cube([200, 500, 0], 150), [0, 0, 0]);
    let stats = sim.step(STEP_120);
    assert_eq!(stats.pushed, 2);
    assert_eq!(stats.clamped, 0, "no motion, nothing to sweep");
    let a = sim.space(1).expect("space").mover(1).expect("a").body();
    let b = sim.space(1).expect("space").mover(2).expect("b").body();
    assert!(!a.overlaps(&b), "{:?} vs {:?}", a, b);
}

#[test]
fn without_passes_the_overlap_stays() {
    let mut sim = Sim::new(2_000).with_push_passes(0);
    sim.space_mut(1)
        .add_body(1, Aabb::cube([0, 500, 0], 150), [0, 0, 0])
        .add_body(2, Aabb::cube([200, 500, 0], 150), [0, 0, 0]);
    let stats = sim.step(STEP_120);
    assert_eq!(stats.pushed, 0);
    let a = sim.space(1).expect("space").mover(1).expect("a").body();
    let b = sim.space(1).expect("space").mover(2).expect("b").body();
    assert!(a.overlaps(&b), "no passes, still overlapping");
}

#[test]
fn a_full_crossing_inside_one_step_is_stopped() {
    // M1.58 wrote this case down as a limit: they cross and end apart, so
    // depenetration saw nothing. The sweep sees the path, not the end state.
    let mut sim = Sim::new(2_000);
    sim.space_mut(1)
        .add_body(1, Aabb::cube([0, 500, 0], 150), fast())
        .add_body(2, Aabb::cube([1_000, 500, 0], 150), [-216_000, 0, 0]);
    let stats = sim.step(STEP_120);
    assert_eq!(stats.clamped, 2, "both sides lose their share");
    assert_eq!(
        stats.pushed, 0,
        "nothing to separate: they never overlapped"
    );
    let a = sim.space(1).expect("space").mover(1).expect("a");
    let b = sim.space(1).expect("space").mover(2).expect("b");
    assert!(a.body().center()[0] < b.body().center()[0], "no swap");
    assert!(!a.body().overlaps(&b.body()));
    let gap = b.body().min[0] - a.body().max[0];
    assert!(
        (SKIN_MM..=2 * SKIN_MM).contains(&gap),
        "gap {} should be the skin plus truncation",
        gap
    );
    assert!(a.clamped() && b.clamped());
    assert!(a.was_blocked() && b.was_blocked());
}

#[test]
fn an_immovable_body_blocks_a_fast_one_and_does_not_move() {
    let mut sim = Sim::new(2_000);
    sim.space_mut(1)
        .add_body(1, Aabb::cube([0, 500, 0], 150), fast());
    sim.space_mut(1)
        .add_body_mass(2, Aabb::cube([1_000, 500, 0], 150), [0, 0, 0], 0);
    for _ in 0..4 {
        sim.step(STEP_120);
    }
    let space = sim.space(1).expect("space");
    let a = space.mover(1).expect("a").body();
    let b = space.mover(2).expect("b").body();
    assert_eq!(b.center(), [1_000, 500, 0], "mass 0 never moves");
    assert_eq!(a.center()[0], 1_000 - 150 - 150 - SKIN_MM);
    assert!(a.center()[0] < 1_000, "it never got past the blocker");
    let still = space.mover(2).expect("b");
    assert_eq!(still.velocity(), [0, 0, 0], "and it keeps its velocity");
    let pusher = space.mover(1).expect("a");
    assert_eq!(pusher.velocity(), [0, 0, 0], "the pusher is stopped dead");
}

#[test]
fn a_pusher_moves_the_body_it_hits() {
    // Equal masses, inelastic: 1 800 mm/step splits into 900 each, and the
    // pair then travels together — this is the whole point of the impulse.
    let mut sim = Sim::new(2_000);
    sim.space_mut(1)
        .add_body(1, Aabb::cube([0, 500, 0], 150), fast())
        .add_body(2, Aabb::cube([1_000, 500, 0], 150), [0, 0, 0]);
    let first = sim.step(STEP_120);
    assert_eq!(first.impulses, 1);
    let space = sim.space(1).expect("space");
    assert_eq!(space.mover(1).expect("a").velocity()[0], 108_000);
    assert_eq!(space.mover(2).expect("b").velocity()[0], 108_000);
    // The pair is touching (to the skin) and the box has not moved yet: the
    // exchange pays out on the next step.
    let box_before = space.mover(2).expect("b").body().center()[0];
    assert_eq!(box_before, 1_000);
    for _ in 0..3 {
        sim.step(STEP_120);
    }
    let space = sim.space(1).expect("space");
    let a = space.mover(1).expect("a").body();
    let b = space.mover(2).expect("b").body();
    assert!(
        b.center()[0] > 2_000,
        "the box was pushed: {}",
        b.center()[0]
    );
    assert_eq!(
        b.min[0] - a.max[0],
        SKIN_MM,
        "and the pusher stayed in contact instead of overlapping"
    );
}

#[test]
fn a_heavy_body_takes_less_of_the_velocity() {
    let mut sim = Sim::new(2_000);
    sim.space_mut(1)
        .add_body(1, Aabb::cube([0, 500, 0], 150), fast());
    sim.space_mut(1)
        .add_body_mass(2, Aabb::cube([1_000, 500, 0], 150), [0, 0, 0], 9);
    let stats = sim.step(STEP_120);
    assert_eq!(stats.impulses, 1);
    let space = sim.space(1).expect("space");
    // (1·1 800 + 9·0) / 10 = 180 mm/s common speed.
    assert_eq!(space.mover(1).expect("a").velocity()[0], 21_600);
    assert_eq!(space.mover(2).expect("b").velocity()[0], 21_600);
}

#[test]
fn turning_impulses_off_gives_the_m159_behaviour_back() {
    let mut sim = Sim::new(2_000).with_impulses(false);
    assert!(!sim.impulses());
    sim.space_mut(1)
        .add_body(1, Aabb::cube([0, 500, 0], 150), fast())
        .add_body(2, Aabb::cube([1_000, 500, 0], 150), [0, 0, 0]);
    let stats = sim.step(STEP_120);
    assert_eq!(stats.impulses, 0);
    let space = sim.space(1).expect("space");
    assert_eq!(space.mover(1).expect("a").velocity()[0], 216_000);
    assert_eq!(space.mover(2).expect("b").velocity()[0], 0);
}

#[test]
fn a_body_the_sweep_misses_does_not_block() {
    // Same x motion, far apart in z: the swept boxes never meet.
    let mut sim = Sim::new(2_000);
    sim.space_mut(1)
        .add_body(1, Aabb::cube([0, 500, 0], 150), fast())
        .add_body(2, Aabb::cube([1_000, 500, 4_000], 150), [-216_000, 0, 0]);
    let stats = sim.step(STEP_120);
    assert_eq!(stats.clamped, 0);
    let space = sim.space(1).expect("space");
    assert!(space.mover(1).expect("a").body().center()[0] > 1_000);
}

#[test]
fn turning_the_sweep_off_brings_the_old_crossing_back() {
    let mut sim = Sim::new(2_000).with_swept(false);
    assert!(!sim.swept());
    sim.space_mut(1)
        .add_body(1, Aabb::cube([0, 500, 0], 150), fast())
        .add_body(2, Aabb::cube([1_000, 500, 0], 150), [-216_000, 0, 0]);
    let stats = sim.step(STEP_120);
    assert_eq!(stats.clamped, 0);
    let space = sim.space(1).expect("space");
    let a = space.mover(1).expect("a").body();
    let b = space.mover(2).expect("b").body();
    assert!(a.center()[0] > b.center()[0], "they swapped sides");
}

#[test]
fn a_diagonal_approach_is_stopped_on_the_face_it_hits() {
    let mut sim = Sim::new(2_000);
    sim.space_mut(1)
        .add_body(1, Aabb::cube([0, 0, 0], 150), [216_000, 216_000, 0])
        .add_body(2, Aabb::cube([1_200, 1_200, 0], 150), [0, 0, 0]);
    let stats = sim.step(STEP_120);
    assert_eq!(stats.clamped, 1, "the still body has nothing to lose");
    let space = sim.space(1).expect("space");
    let a = space.mover(1).expect("a").body();
    let b = space.mover(2).expect("b").body();
    assert!(!a.overlaps(&b), "{:?} vs {:?}", a, b);
    assert!(a.max[0] < b.min[0], "the face it hit is separated");
    assert!(
        (a.center()[0] - a.center()[1]).abs() <= SKIN_MM,
        "kept the 45° angle"
    );
}

#[test]
fn a_row_born_overlapping_separates_and_stays_separated() {
    // Ten bodies of half-extent 100 born 10 mm apart: every pair overlaps, and
    // a sequential sweep settled at a permanent 4 mm. Jacobi rounds converge.
    let mut sim = Sim::new(2_000);
    for i in 0..10u64 {
        sim.space_mut(1)
            .add_body(i, Aabb::cube([i as i64 * 10, 100, 0], 100), [0, 0, 0]);
    }
    let first = sim.step(STEP_120);
    assert_eq!(first.pushed, 10, "every body took part");
    assert!(first.pushed_mm > 0, "the separation is counted");
    let mut last = first;
    for _ in 0..8 {
        last = sim.step(STEP_120);
    }
    assert_eq!(last.pushed, 0, "nothing left to separate");
    assert_eq!(last.pushed_mm, 0, "and nothing to report");
    let mut xs: Vec<i64> = sim
        .space(1)
        .expect("space")
        .movers()
        .iter()
        .map(|mover| mover.body().center()[0])
        .collect();
    xs.sort_unstable();
    for pair in xs.windows(2) {
        assert_eq!(pair[1] - pair[0], 200, "touching, not overlapping: {xs:?}");
    }
}

#[test]
fn a_short_row_converges_even_with_two_passes() {
    // Fewer rounds per step is slower, not stuck: four bodies need four steps
    // with two Jacobi rounds where sixteen rounds take one.
    let mut sim = Sim::new(2_000).with_push_passes(2);
    for i in 0..4u64 {
        sim.space_mut(1)
            .add_body(i, Aabb::cube([i as i64 * 10, 100, 0], 100), [0, 0, 0]);
    }
    for _ in 0..8 {
        sim.step(STEP_120);
    }
    let mut xs: Vec<i64> = sim
        .space(1)
        .expect("space")
        .movers()
        .iter()
        .map(|mover| mover.body().center()[0])
        .collect();
    xs.sort_unstable();
    for pair in xs.windows(2) {
        assert_eq!(pair[1] - pair[0], 200, "{xs:?}");
    }
}

#[test]
fn pushed_mm_reports_pair_separation_not_only_wall_clamps() {
    // Two bodies overlapping by 50 mm and nothing else: the only millimetres
    // this step applies are the separation, and they must be reported.
    let mut sim = Sim::new(2_000);
    sim.space_mut(1)
        .add_body(1, Aabb::cube([0, 100, 0], 100), [0, 0, 0]);
    sim.space_mut(1)
        .add_body(2, Aabb::cube([150, 100, 0], 100), [0, 0, 0]);
    let stats = sim.step(STEP_120);
    assert_eq!(stats.pushed, 2);
    assert_eq!(stats.pushed_mm, 50, "25 mm each, 50 mm in total");
    assert_eq!(stats.clamped, 0, "no walls involved");
}

#[test]
fn a_queue_piles_up_behind_a_stopped_leader_without_overlapping() {
    // Leader parked at x = 10 000, three followers 1 000 mm apart, each a bit
    // slower than the one behind it, so every pair has relative motion and the
    // chain has something to resolve.
    fn run(swept: bool) -> Vec<Aabb> {
        let mut sim = Sim::new(2_000).with_swept(swept);
        sim.space_mut(1)
            .add_body(0, Aabb::cube([10_000, 500, 0], 150), [0, 0, 0]);
        sim.space_mut(1)
            .add_body(1, Aabb::cube([1_000, 500, 0], 150), [216_000, 0, 0])
            .add_body(2, Aabb::cube([2_000, 500, 0], 150), [180_000, 0, 0])
            .add_body(3, Aabb::cube([3_000, 500, 0], 150), [144_000, 0, 0]);
        for _ in 0..10 {
            sim.step(STEP_120);
            let bodies: Vec<Aabb> = sim
                .space(1)
                .expect("space")
                .movers()
                .iter()
                .map(|mover| mover.body())
                .collect();
            for pair in bodies.windows(2) {
                assert!(
                    !pair[0].overlaps(&pair[1]),
                    "step ended overlapping: {:?} vs {:?}",
                    pair[0],
                    pair[1]
                );
            }
        }
        sim.space(1)
            .expect("space")
            .movers()
            .iter()
            .map(|mover| mover.body())
            .collect()
    }

    let bodies = run(true);
    assert!(
        bodies[1..]
            .windows(2)
            .all(|pair| pair[0].min[0] < pair[1].min[0]),
        "the followers kept their order"
    );
    assert_eq!(bodies[0].center()[0], 10_000, "the leader never moves");
    assert!(
        bodies[1..]
            .iter()
            .all(|body| body.max[0] <= bodies[0].min[0]),
        "nobody got past the leader"
    );

    let naive = run(false);
    assert!(
        naive[1..].iter().any(|body| body.min[0] > 10_000),
        "without the sweep the queue drives straight through the leader"
    );
}

#[test]
fn stats_count_what_the_step_did() {
    let mut sim = Sim::new(2_000);
    sim.space_mut(1)
        .add_static(wall(3_000))
        .add_body(1, Aabb::cube([2_800, 500, 0], 150), fast())
        .add_body(2, Aabb::cube([0, 500, 4_000], 150), fast());
    sim.space_mut(2)
        .add_body(3, Aabb::cube([0, 500, 0], 150), fast());

    let stats = sim.step(STEP_120);
    assert_eq!(stats.spaces, 2);
    assert_eq!(stats.bodies, 3);
    assert_eq!(stats.slides, 1);
    assert_eq!(stats.blocked, 1);
    assert_eq!(stats.pushed_mm, 0);
    assert_eq!(stats.clamped, 0, "the two bodies are 4 m apart in z");
}

#[test]
fn removing_spaces_and_bodies_is_clean() {
    let mut sim = Sim::new(2_000);
    sim.space_mut(1)
        .add_body(1, Aabb::cube([0, 500, 0], 150), fast());
    assert!(sim.space_mut(1).remove_body(1));
    assert!(!sim.space_mut(1).remove_body(1));
    assert!(sim.remove_space(1));
    assert!(!sim.remove_space(1));
    assert!(sim.spaces().is_empty());
    assert_eq!(sim.step(STEP_120), StepStats::default());
}
