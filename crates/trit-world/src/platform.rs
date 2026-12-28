//! Riding platforms: constants, stuck bodies, `Platform` and its `World` impl block.

use super::*;

/// How close a body's bottom has to be to a platform's top face to ride it.
pub const RIDE_SKIN_MM: i64 = 2;

/// Tangential grip used for a sphere-sphere contact, per mille.
///
/// Sphere pairs have no scene field yet; a contact transfers tangential
/// momentum with full grip. A per-pair material is a later contract change.
pub(super) const SPHERE_PAIR_GRIP_PERMILLE: u16 = 1_000;

/// Linear / angular velocity pair after a sphere-sphere impulse.
pub(super) type SpherePairImpulse = ([i64; 3], [i64; 3], [i64; 3], [i64; 3]);

/// A body that has been asking to move and getting nowhere.
///
/// The counter lives in the solver (it is the only place that knows what the
/// caller asked for), is copied to [`Body::stuck_ticks`] at the end of every
/// tick, and is read by the checker through the world bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StuckBody {
    /// Zone the body is in.
    pub zone: u64,
    /// Body id.
    pub body: u64,
    /// Consecutive ticks without progress.
    pub ticks: u32,
}

/// A static body that moves every tick and carries the bodies standing on it.
///
/// This is the first thing in the world that moves without being pushed: its
/// velocity is level animation, not physics. A rider is translated by the same
/// delta the platform moves, with the sideways part scaled by the platform's
/// `friction_permille`; there is still no torque and no relative-velocity
/// solver. A body the platform sweeps through is recorded as a
/// [`StaticSweep`] exactly like a hand-moved door. The static body keeps its own
/// shape: a capsule platform moves as a capsule, not as its envelope box.
///
/// A sphere with a non-zero `rolling_grip_permille` is the exception: its
/// horizontal motion gets a tangential contact impulse on both velocity and
/// spin, and the positional carry only covers the residual. Rolling can
/// therefore change where the sphere goes after it leaves the platform, and an
/// existing spin can start it moving on a stationary platform. The vertical
/// delta is still carried, which keeps lifts from launching a rider. See
/// [`World::rolling_grip_impulse`].
///
/// The carry does not change the rider's solver velocity, so it cannot be
/// applied twice. Instead, the platform velocity is copied to
/// [`Body::support_velocity_mm_s`] while the ride lasts and added to the rider's
/// velocity once when that support ends; see [`World::tick`]. A gripped sphere
/// has no support velocity because its velocity already contains the platform
/// motion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Platform {
    /// Zone it belongs to.
    pub zone: u64,
    /// Static body id, usable with [`World::remove_static`].
    pub id: u64,
    /// Velocity, millimetres per second.
    pub velocity_mm_s: [i64; 3],
    /// Fraction of the platform's horizontal delta that reaches a rider, per
    /// mille: 1000 is static friction (full carry), 0 is a frictionless top.
    /// Vertical motion is always carried; only the sideways component slips.
    pub friction_permille: u16,
    /// How strongly a supported sphere's contact slip is cancelled by a
    /// tangential impulse, per mille.
    ///
    /// `0` keeps the M1.122 kinematic carry: the sphere is translated
    /// positionally and only its spin is derived. A positive value applies the
    /// M1.123 contact impulse to both the sphere's linear and angular velocity;
    /// the positional carry then only covers the residual platform delta. The
    /// platform surface velocity already includes `friction_permille`, so a
    /// frictionless top falls back to the M1.122 path instead of pulling the
    /// sphere. Vertical motion is always carried, never turned into velocity.
    pub rolling_grip_permille: u16,
}

impl World {
    /// An empty world whose per-zone grids use `cell_mm` cells.
    pub fn new(cell_mm: i64) -> Self {
        Self {
            sim: Sim::new(cell_mm),
            cell_mm: cell_mm.max(trit_sim::SKIN_MM * 2),
            zones: Vec::new(),
            ticks: 0,
            grid_rebuilds: 0,
            grid_updates: 0,
            next_body: 1,
            next_static: 1,
            last_stats: None,
            triggers: Vec::new(),
            trigger_inside: HashMap::new(),
            trigger_events: Vec::new(),
            next_trigger: 1,
            contacts: Vec::new(),
            prev_contacts: Vec::new(),
            contact_events: Vec::new(),
            pending_sweeps: Vec::new(),
            static_sweeps: Vec::new(),
            bounds: HashMap::new(),
            platforms: HashMap::new(),
            static_assets: HashMap::new(),
            static_rolling_grips: HashMap::new(),
            static_frictions: HashMap::new(),
            static_prev: HashMap::new(),
            fields: Vec::new(),
            next_field: 1,
            joints: Vec::new(),
            next_joint: 1,
            joint_warm: std::collections::BTreeMap::new(),
            obb_warm: std::collections::BTreeMap::new(),
            sleep_enabled: false,
            sleeping: std::collections::BTreeSet::new(),
            sleep_idle: std::collections::BTreeMap::new(),
            derived_bodies: std::collections::BTreeSet::new(),
        }
    }

    /// The solver's counters for `zone`'s last step.
    ///
    /// `None` means the zone has no solver space (it was never spawned into, or
    /// was removed); a zone that exists always has one after its first tick.
    pub fn zone_solve(&self, zone: u64) -> Option<ZoneSolve> {
        self.sim
            .space(zone)
            .map(|space| ZoneSolve::of(space.last()))
    }

    /// Set (or clear) the volume `zone`'s bodies must stay inside.
    ///
    /// Bounds are a level rule, not geometry: the solver never pushes against
    /// them, so a body outside them keeps going. The checker reports it as
    /// `out-of-bounds`; a game that wants a floor under the void adds real
    /// geometry or teleports the body back itself.
    pub fn set_bounds(&mut self, zone: u64, bounds: Option<Aabb>) {
        match bounds {
            Some(aabb) => {
                self.bounds.insert(zone, aabb);
            }
            None => {
                self.bounds.remove(&zone);
            }
        }
    }

    /// The volume `zone`'s bodies must stay inside, if one was set.
    pub fn bounds(&self, zone: u64) -> Option<Aabb> {
        self.bounds.get(&zone).copied()
    }

    /// Every zone's bounds, in zone id order.
    pub fn bounds_all(&self) -> Vec<(u64, Aabb)> {
        let mut all: Vec<(u64, Aabb)> = self.bounds.iter().map(|(k, v)| (*k, *v)).collect();
        all.sort_unstable_by_key(|(zone, _)| *zone);
        all
    }

    /// The solver, for settings (`swept`, `push_passes`, …) that are not per zone.
    pub fn sim(&self) -> &Sim {
        &self.sim
    }

    /// Rebuild with a solver that resolves overlaps in at most `passes` rounds.
    ///
    /// `0` turns depenetration off: overlapping bodies stay overlapping, and
    /// [`WorldStats::solver`] reports `pushed == 0` while the geometry says
    /// otherwise — which is exactly what a check gate has to be able to see.
    pub fn with_push_passes(mut self, passes: u8) -> Self {
        self.sim = self.sim.with_push_passes(passes);
        self
    }

    /// Turn the body sweep on or off (on by default); forwards to
    /// [`trit_sim::Sim::with_swept`]. Serialized in scene v20 as `solver`.
    pub fn with_swept(mut self, swept: bool) -> Self {
        self.sim = self.sim.with_swept(swept);
        self
    }

    /// Set the sweep passes per step; forwards to
    /// [`trit_sim::Sim::with_sweep_passes`]. Serialized in scene v20.
    pub fn with_sweep_passes(mut self, passes: u8) -> Self {
        self.sim = self.sim.with_sweep_passes(passes);
        self
    }

    /// Turn contact momentum exchange on or off; forwards to
    /// [`trit_sim::Sim::with_impulses`]. Serialized in scene v20.
    pub fn with_impulses(mut self, impulses: bool) -> Self {
        self.sim = self.sim.with_impulses(impulses);
        self
    }

    /// Set the maximum slides resolved per mover per step (`0` clamps to `1`);
    /// forwards to [`trit_sim::Sim::with_max_slides`]. Serialized in scene v20.
    pub fn with_max_slides(mut self, max_slides: u8) -> Self {
        self.sim = self.sim.with_max_slides(max_slides);
        self
    }

    /// Record end-of-step touching pairs (off by default).
    ///
    /// Forwards to [`trit_sim::Sim::with_contacts`]. The pairs are available as
    /// [`World::contacts`] after the next tick; turning this on cannot change
    /// where a body ends up. Serialized in scene v20 as `solver`, so a replay
    /// rebuilt from scene text observes the same contact pairs.
    pub fn with_contacts(mut self, enabled: bool) -> Self {
        self.sim = self.sim.with_contacts(enabled);
        self
    }

    /// Touching pairs from the most recent [`World::tick`], across all zones.
    ///
    /// `Contact::space` is the zone id. Empty when contacts were not enabled.
    pub fn contacts(&self) -> &[Contact] {
        &self.contacts
    }
}
