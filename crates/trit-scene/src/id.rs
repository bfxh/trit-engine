//! Stable entity identifiers.

use std::fmt;

/// A stable, non-zero entity identifier.
///
/// Identifiers are allocated monotonically and are never reused, even after
/// their entity is despawned. The wrapped value is public so tests and data
/// adapters can round-trip raw numbers, but `0` is never valid; operations on
/// `EntityId(0)` report the entity as not found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EntityId(pub u64);

impl EntityId {
    /// Builds an identifier, rejecting zero.
    #[must_use]
    pub const fn new(raw: u64) -> Option<Self> {
        if raw == 0 {
            None
        } else {
            Some(Self(raw))
        }
    }

    /// Alias for [`EntityId::new`].
    #[must_use]
    pub const fn from_u64(raw: u64) -> Option<Self> {
        Self::new(raw)
    }

    /// Returns the raw numeric value.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Alias for [`EntityId::get`].
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }

    /// Whether the wrapped value is non-zero.
    #[must_use]
    pub const fn is_valid(self) -> bool {
        self.0 != 0
    }
}

impl fmt::Display for EntityId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl TryFrom<u64> for EntityId {
    type Error = ();

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        Self::new(value).ok_or(())
    }
}

impl From<EntityId> for u64 {
    fn from(id: EntityId) -> Self {
        id.0
    }
}
