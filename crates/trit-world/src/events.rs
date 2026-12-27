//! Triggers, sweeps, contacts, stats and contact diffing.

use super::*;

/// A non-solid volume that reports bodies entering and leaving it.
///
/// Triggers do not touch the solver: they are gameplay volumes (checkpoints,
/// doors, damage zones), not obstacles. A body is inside when its box strictly
/// overlaps the trigger's box; a body exactly on the boundary is outside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trigger {
    /// Stable id, unique across the world.
    pub id: u64,
    /// Zone the volume lives in. It only sees that zone's bodies.
    pub zone: u64,
    /// The volume, in the same millimetre frame as the bodies.
    pub aabb: Aabb,
}

/// Which way a body crossed a trigger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriggerPhase {
    /// The body was outside after the previous tick and is inside after this one.
    Enter,
    /// The body was inside after the previous tick and is outside after this one.
    Exit,
}

/// One body crossing one trigger during one [`World::tick`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TriggerEvent {
    /// The trigger that changed.
    pub trigger: u64,
    /// The body that entered or left.
    pub body: u64,
    /// Direction of the crossing.
    pub phase: TriggerPhase,
}

/// A piece of geometry whose one-edit move crossed a body.
///
/// [`World::move_static`] is a teleport: the box is somewhere else on the next
/// read and nothing sweeps it. If the box's path went through a body, that body
/// was never blocked, never touched, and never had a chance to react — the door
/// went through the player. Only the edit knows both boxes, so the record is made
/// there and handed to the next [`World::tick`] (the same one-tick shape as
/// [`ContactEvent`]).
///
/// It is a *crossing*: a body that ends inside the new box is an overlap
/// ([`crate::Zone::statics`] / the checker's `static-overlap`), not a sweep, and
/// is not reported here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaticSweep {
    /// Zone the geometry lives in.
    pub zone: u64,
    /// The geometry that moved, by its stable id.
    pub geometry: u64,
    /// The body its path crossed.
    pub body: u64,
    /// How far the box had travelled when it first reached the body, millimetres.
    pub travelled_mm: i64,
}

/// Whether a contact just began, persisted, or ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ContactPhase {
    /// The pair was not touching after the previous tick.
    Begin,
    /// The pair was already touching after the previous tick.
    Stay,
    /// The pair was touching after the previous tick and is not now.
    End,
}

/// A [`Contact`] with the edge it made this tick.
///
/// `contact` is the pair as of the current tick for `Begin` / `Stay`, and the
/// last state it had for `End` (the pair is gone, so there is no current state).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContactEvent {
    /// The pair, with its depth, dominant axis and exact normal.
    pub contact: Contact,
    /// The edge this pair made.
    pub phase: ContactPhase,
}

/// What one [`World::tick`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorldStats {
    /// Ticks run so far.
    pub ticks: u64,
    /// Bodies across all zones.
    pub bodies: u64,
    /// Zones whose grid was fully rebuilt by this tick.
    pub grid_rebuilds: u64,
    /// Body boxes patched into zone grids incrementally by this tick.
    pub grid_updates: u64,
    /// Bodies asleep at the end of this tick.
    pub sleeping_bodies: u64,
    /// Body iterations skipped because the body was asleep (contacts, spin
    /// integration, joints, OBB contacts, grid patch and support passes).
    pub solver_skipped: u64,
    /// The solver's own counters for the step.
    pub solver: StepStats,
}

impl Default for World {
    fn default() -> Self {
        Self::new(2_000)
    }
}

/// Order contacts by the pair alone; depth, axis and normal change every tick.
pub(super) fn pair_cmp(a: &Contact, b: &Contact) -> std::cmp::Ordering {
    (a.space, a.body, a.other).cmp(&(b.space, b.body, b.other))
}

/// Merge two pair-sorted contact lists into one edge per pair.
pub(super) fn diff_contacts(prev: &[Contact], current: &[Contact]) -> Vec<ContactEvent> {
    use std::cmp::Ordering;
    let mut events = Vec::with_capacity(prev.len().max(current.len()));
    let (mut i, mut j) = (0, 0);
    while i < prev.len() && j < current.len() {
        let event = match pair_cmp(&prev[i], &current[j]) {
            Ordering::Less => {
                let event = ContactEvent {
                    contact: prev[i],
                    phase: ContactPhase::End,
                };
                i += 1;
                event
            }
            Ordering::Greater => {
                let event = ContactEvent {
                    contact: current[j],
                    phase: ContactPhase::Begin,
                };
                j += 1;
                event
            }
            Ordering::Equal => {
                let event = ContactEvent {
                    contact: current[j],
                    phase: ContactPhase::Stay,
                };
                i += 1;
                j += 1;
                event
            }
        };
        events.push(event);
    }
    for contact in &prev[i..] {
        events.push(ContactEvent {
            contact: *contact,
            phase: ContactPhase::End,
        });
    }
    for contact in &current[j..] {
        events.push(ContactEvent {
            contact: *contact,
            phase: ContactPhase::Begin,
        });
    }
    events
}
