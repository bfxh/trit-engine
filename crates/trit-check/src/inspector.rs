//! One policy switch for the three ways to watch a world.
//!
//! The pieces already exist: [`Checker::observe`] audits everything,
//! [`Checker::observe_next`] audits one zone per frame, [`Gate::observe`] judges a
//! tick against the solver's books. What a game loop should not do is remember
//! which entry to call and when — that is a policy, and policies are switches.
//! [`Inspector`] owns all three and answers one call per frame.
//!
//! The modes are not equivalent, and the facade does not pretend they are:
//!
//! - [`InspectionMode::Audit`] — whole world every frame. The most expensive and
//!   the only mode that sees every zone every frame.
//! - [`InspectionMode::Rotate`] — one zone per frame, cursor inside the checker.
//!   Cheap enough for production, but a one-frame defect can fall between turns.
//! - [`InspectionMode::Gate`] — geometric checks **plus** the solver's counters,
//!   per zone, for the tick that just ran. Answers "clean because nothing
//!   happened" vs "clean because the solver fixed it"; needs `world.tick` first.

use trit_world::World;

use crate::{Camera, CheckConfig, Checker, Gate, GateVerdict, Health, Report};

/// How an [`Inspector`] watches the world.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InspectionMode {
    /// Audit the whole world on every call.
    Audit,
    /// Audit one zone per call, rotating.
    Rotate,
    /// Judge the latest tick against the solver's per-zone books.
    Gate,
}

impl InspectionMode {
    /// A name for tables and logs.
    pub fn name(&self) -> &'static str {
        match self {
            InspectionMode::Audit => "audit",
            InspectionMode::Rotate => "rotate",
            InspectionMode::Gate => "gate",
        }
    }
}

/// One policy over the checker and the gate.
#[derive(Debug)]
pub struct Inspector {
    config: CheckConfig,
    mode: InspectionMode,
    checker: Checker,
    gate: Gate,
}

impl Default for Inspector {
    fn default() -> Self {
        Self::new(CheckConfig::default())
    }
}

/// What one [`Inspector::frame`] did.
///
/// `report` is present in `Audit` / `Rotate` (borrowed from the checker, no copy),
/// `gate` in `Gate`. `zone` names the zone a `Rotate` turn audited.
#[derive(Debug)]
pub struct FrameInspection<'a> {
    /// The mode that produced this frame.
    pub mode: InspectionMode,
    /// Zone audited this frame (`Rotate` only).
    pub zone: Option<u64>,
    /// The report, for `Audit` / `Rotate`.
    pub report: Option<&'a Report>,
    /// The tick verdict, for `Gate`.
    pub gate: Option<GateVerdict>,
}

impl FrameInspection<'_> {
    /// Findings in this frame's report; `0` for `Gate` (use `gate` instead).
    pub fn findings(&self) -> usize {
        self.report.map_or(0, |report| report.findings().len())
    }

    /// This frame saw nothing wrong.
    pub fn is_clean(&self) -> bool {
        match (self.report, self.gate) {
            (Some(report), _) => report.is_clean(),
            (None, Some(verdict)) => verdict.is_ok(),
            _ => true,
        }
    }
}

impl Inspector {
    /// An inspector in [`InspectionMode::Audit`].
    pub fn new(config: CheckConfig) -> Self {
        Self {
            config,
            mode: InspectionMode::Audit,
            checker: Checker::new(),
            gate: Gate::new(config),
        }
    }

    /// An inspector with a mode chosen up front.
    pub fn with_mode(config: CheckConfig, mode: InspectionMode) -> Self {
        let mut inspector = Self::new(config);
        inspector.set_mode(mode);
        inspector
    }

    /// The current mode.
    pub fn mode(&self) -> InspectionMode {
        self.mode
    }

    /// Switch policy.
    ///
    /// Entering `Gate` starts a fresh gate: its history counts ticks it saw, and
    /// frames spent in another mode are not ticks. Leaving `Gate` keeps the last
    /// gate around for [`Inspector::gate`] to read, but stops judging.
    pub fn set_mode(&mut self, mode: InspectionMode) {
        if mode == InspectionMode::Gate && self.mode != InspectionMode::Gate {
            self.gate = Gate::new(self.config);
        }
        self.mode = mode;
    }

    /// Inspect according to the current mode.
    pub fn frame(&mut self, world: &World, camera: Option<&Camera>) -> FrameInspection<'_> {
        let mode = self.mode;
        match mode {
            InspectionMode::Audit => {
                self.checker.observe(world, camera, &self.config);
                FrameInspection {
                    mode,
                    zone: None,
                    report: Some(self.checker.report()),
                    gate: None,
                }
            }
            InspectionMode::Rotate => {
                let zone = world
                    .zones()
                    .get(self.checker.cursor())
                    .map(|zone| zone.id());
                self.checker.observe_next(world, camera, &self.config);
                FrameInspection {
                    mode,
                    zone,
                    report: Some(self.checker.report()),
                    gate: None,
                }
            }
            InspectionMode::Gate => FrameInspection {
                mode,
                zone: None,
                report: None,
                gate: self.gate.observe(world),
            },
        }
    }

    /// Folded history of the checker (both audit and rotation feed it).
    pub fn health(&self) -> &Health {
        self.checker.health()
    }

    /// The checker behind this inspector.
    pub fn checker(&self) -> &Checker {
        &self.checker
    }

    /// The gate behind this inspector (its history survives mode switches out).
    pub fn gate(&self) -> &Gate {
        &self.gate
    }
}
