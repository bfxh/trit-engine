//! IK constants and the `IkChain` descriptor.
//!
//! Split out of `ik.rs` in round 107; same code, own module.

use super::*;

/// Version number in the IK text header.
pub const IK_FORMAT_VERSION: u32 = 1;

/// Exact IK text header line.
pub const IK_HEADER: &str = "trit-anim-ik 1";

/// Maximum number of chains in one [`IkMetadata`].
pub const MAX_IK_CHAINS: usize = 64;

/// Maximum number of joints in one [`IkChain`].
pub const MAX_IK_JOINTS_PER_CHAIN: usize = 64;

/// Maximum total number of joints across all chains of one [`IkMetadata`].
pub const MAX_IK_JOINTS: usize = 256;

/// Minimum IK solver iterations per chain.
pub const MIN_IK_ITERATIONS: u16 = 1;

/// Maximum IK solver iterations per chain.
pub const MAX_IK_ITERATIONS: u16 = 64;

/// Default IK solver iterations used by [`IkChain::new`].
pub const DEFAULT_IK_ITERATIONS: u16 = 16;

/// Maximum accepted size of one IK metadata text document (256 KiB).
pub const MAX_IK_TEXT_BYTES: usize = 256 * 1024;

/// Default IK tolerance in millimetres used by [`IkChain::new`].
pub const DEFAULT_IK_TOLERANCE_MM: u32 = 1;

/// Description of one IK chain (metadata only, no solver).
#[derive(Clone, Debug, PartialEq)]
pub struct IkChain {
    /// Chain name (1 to 64 bytes, no control characters, unique in metadata).
    pub name: String,
    /// Non-zero root entity anchoring the chain.
    pub root: EntityId,
    /// Joint entities from root-most to effector-most; 2 to
    /// [`MAX_IK_JOINTS_PER_CHAIN`] distinct non-zero entities, with `effector`
    /// as the last entry.
    pub joints: Vec<EntityId>,
    /// Effector entity; must equal the last element of `joints`.
    pub effector: EntityId,
    /// Optional pole target; must be non-zero, differ from `root` and not be
    /// one of the `joints`.
    pub pole: Option<EntityId>,
    /// Blend weight in `0.0..=1.0`; must be finite.
    pub weight: f32,
    /// Solver iteration count in `1..=[`MAX_IK_ITERATIONS`]`.
    pub iterations: u16,
    /// Solver tolerance in millimetres (non-negative).
    pub tolerance_mm: u32,
}

impl IkChain {
    /// Builds a chain with default `pole = None`, `weight = 1.0`,
    /// `iterations = DEFAULT_IK_ITERATIONS` (16) and `tolerance_mm = 1`.
    /// The chain is not validated until [`IkChain::validate`] or
    /// [`IkMetadata::add_chain`] is called.
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        root: EntityId,
        joints: Vec<EntityId>,
        effector: EntityId,
    ) -> Self {
        Self {
            name: name.into(),
            root,
            joints,
            effector,
            pole: None,
            weight: 1.0,
            iterations: DEFAULT_IK_ITERATIONS,
            tolerance_mm: DEFAULT_IK_TOLERANCE_MM,
        }
    }

    /// Returns this chain with `pole` set.
    #[must_use]
    pub fn with_pole(mut self, pole: EntityId) -> Self {
        self.pole = Some(pole);
        self
    }

    /// Returns this chain with `weight` set.
    #[must_use]
    pub fn with_weight(mut self, weight: f32) -> Self {
        self.weight = weight;
        self
    }

    /// Returns this chain with `iterations` set.
    #[must_use]
    pub fn with_iterations(mut self, iterations: u16) -> Self {
        self.iterations = iterations;
        self
    }

    /// Returns this chain with `tolerance_mm` set.
    #[must_use]
    pub fn with_tolerance_mm(mut self, tolerance_mm: u32) -> Self {
        self.tolerance_mm = tolerance_mm;
        self
    }

    /// Validates every rule of the chain (see the module documentation).
    ///
    /// # Errors
    ///
    /// - [`AnimError::InvalidName`]: the chain name violates the shared name
    ///   rule.
    /// - [`AnimError::LimitExceeded`]: more than [`MAX_IK_JOINTS_PER_CHAIN`]
    ///   joints.
    /// - [`AnimError::InvalidIk`]: zero entities, too few joints, duplicate
    ///   joints, a mismatched `effector`, an invalid `pole`, a non-finite or
    ///   out-of-range `weight` or an out-of-range `iterations`.
    pub fn validate(&self) -> Result<(), AnimError> {
        validate_name("IK chain name", &self.name)?;
        if !self.root.is_valid() {
            return Err(AnimError::InvalidIk(format!(
                "chain {:?}: root entity must be non-zero",
                self.name
            )));
        }
        if self.joints.len() < 2 {
            return Err(AnimError::InvalidIk(format!(
                "chain {:?}: at least 2 joints are required, found {}",
                self.name,
                self.joints.len()
            )));
        }
        if self.joints.len() > MAX_IK_JOINTS_PER_CHAIN {
            return Err(AnimError::LimitExceeded {
                what: "IK chain joints",
                limit: MAX_IK_JOINTS_PER_CHAIN,
                actual: self.joints.len(),
            });
        }
        let mut seen: BTreeSet<EntityId> = BTreeSet::new();
        for &joint in &self.joints {
            if !joint.is_valid() {
                return Err(AnimError::InvalidIk(format!(
                    "chain {:?}: joint entities must be non-zero",
                    self.name
                )));
            }
            if !seen.insert(joint) {
                return Err(AnimError::InvalidIk(format!(
                    "chain {:?}: duplicate joint entity {joint}",
                    self.name
                )));
            }
        }
        if !self.effector.is_valid() {
            return Err(AnimError::InvalidIk(format!(
                "chain {:?}: effector entity must be non-zero",
                self.name
            )));
        }
        if self.joints.last() != Some(&self.effector) {
            return Err(AnimError::InvalidIk(format!(
                "chain {:?}: effector {} must be the last joint (last joint is {})",
                self.name,
                self.effector,
                self.joints
                    .last()
                    .map_or_else(|| "none".to_owned(), |id| id.to_string())
            )));
        }
        if let Some(pole) = self.pole {
            if !pole.is_valid() {
                return Err(AnimError::InvalidIk(format!(
                    "chain {:?}: pole entity must be non-zero",
                    self.name
                )));
            }
            if pole == self.root {
                return Err(AnimError::InvalidIk(format!(
                    "chain {:?}: pole {pole} must differ from the root entity",
                    self.name
                )));
            }
            if seen.contains(&pole) {
                return Err(AnimError::InvalidIk(format!(
                    "chain {:?}: pole {pole} must not be one of the joints",
                    self.name
                )));
            }
        }
        if !self.weight.is_finite() || !(0.0..=1.0).contains(&self.weight) {
            return Err(AnimError::InvalidIk(format!(
                "chain {:?}: weight {} must be finite and within 0..=1",
                self.name, self.weight
            )));
        }
        if self.iterations < MIN_IK_ITERATIONS || self.iterations > MAX_IK_ITERATIONS {
            return Err(AnimError::InvalidIk(format!(
                "chain {:?}: iterations {} must be in {MIN_IK_ITERATIONS}..={MAX_IK_ITERATIONS}",
                self.name, self.iterations
            )));
        }
        Ok(())
    }
}
