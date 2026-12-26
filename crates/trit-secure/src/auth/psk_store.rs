//! PSK key ids/info and the `AuthStore` credential store.
//!
//! Split out of `auth.rs` in round 107; same code, own module.

use super::*;

/// Identifier of one PSK key version.
///
/// Key ids are allocated by an [`AuthStore`] from a store-wide monotonic
/// counter starting at `1` and are never reused (not even after the user or
/// the key is removed). The value `0` ([`PskKeyId::CURRENT`]) is reserved in
/// `AuthHello` and [`AuthCredentials`] to mean "the server's current key"; it
/// is never assigned to a stored key and cannot be retired. `Display` prints
/// the decimal value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PskKeyId(
    /// Raw numeric key id (`0` means "current key" on the client side).
    pub u32,
);

impl PskKeyId {
    /// Reserved selector asking the server for its current key for the user.
    pub const CURRENT: Self = Self(0);

    /// Whether this is the reserved "current key" selector (`0`).
    pub const fn is_current(self) -> bool {
        self.0 == 0
    }

    /// Raw numeric value.
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl fmt::Display for PskKeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<u32> for PskKeyId {
    fn from(value: u32) -> Self {
        Self(value)
    }
}

/// Public description of one stored PSK key, returned by
/// [`AuthStore::psk_keys`] and [`crate::SecureServer::psk_keys`].
///
/// Contains only the key id and whether it is the user's current key; secret
/// bytes are never exposed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PskKeyInfo {
    /// Never-reused key id of this key version.
    pub id: PskKeyId,
    /// `true` for the user's current key (used when a client requests key id
    /// `0`), `false` for a previous key kept for a grace period.
    pub current: bool,
}

#[derive(Clone)]
pub(super) struct UserKeys {
    pub(super) keys: BTreeMap<PskKeyId, Zeroizing<[u8; AUTH_SECRET_LEN]>>,
    pub(super) current: PskKeyId,
}

/// Bounded, in-memory map from username to one or more 32-byte pre-shared
/// secrets keyed by never-reused [`PskKeyId`].
///
/// The store holds at most `capacity` users ([`DEFAULT_MAX_USERS`] for
/// [`AuthStore::new`]); inserting a new user into a full store fails with
/// [`SecureError::AuthStoreFull`] and inserting an existing username fails with
/// [`SecureError::DuplicateUser`] (it never silently replaces a secret). Keys
/// are validated with [`validate_username`].
///
/// Each user has one current key and up to `max_keys_per_user` keys in total
/// ([`MAX_PSK_KEYS_PER_USER`] by default; see
/// [`AuthStore::with_capacity_and_max_keys`]):
///
/// * [`AuthStore::insert`] creates a user with its initial (current) key.
/// * [`AuthStore::rotate_psk`] requires an existing user, adds a key with a
///   fresh id, and makes it current; the previous current key stays usable as
///   a previous key for a grace period. If the per-user limit is reached the
///   call fails with [`SecureError::PskKeyLimitExceeded`] and no key is
///   added or dropped.
/// * [`AuthStore::retire_psk`] removes a previous key (returns `Ok(false)` for
///   an unknown user or key id). Removing the current key (or the reserved id
///   `0`) fails with [`SecureError::CannotRetireCurrentPskKey`].
/// * [`AuthStore::psk_keys`] lists key ids and which one is current without
///   exposing secrets.
/// * [`AuthStore::remove`] removes the user and all of its keys.
///
/// Key ids are allocated from a single store-wide counter, start at `1`, and
/// are never reused across rotations or user removal; counter overflow is
/// reported as [`SecureError::PskKeyIdExhausted`]. Secret bytes are held in
/// zeroizing memory and wiped when a key is retired, its user is removed, or
/// a copy-on-write store clone is dropped.
///
/// Secrets are never printed: the [`fmt::Debug`] implementation shows only the
/// entry count, capacity, and per-user key limit, and no public accessor hands
/// a stored secret to callers.
#[derive(Clone)]
pub struct AuthStore {
    pub(super) entries: BTreeMap<String, UserKeys>,
    pub(super) capacity: usize,
    pub(super) max_keys_per_user: usize,
    pub(super) next_id: u32,
}

impl AuthStore {
    /// Create an empty store with capacity [`DEFAULT_MAX_USERS`] and
    /// [`MAX_PSK_KEYS_PER_USER`] keys per user.
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_MAX_USERS)
    }

    /// Create an empty store that accepts at most `capacity` users and keeps
    /// at most [`MAX_PSK_KEYS_PER_USER`] keys per user.
    ///
    /// `capacity` is a bound on stored entries, not a preallocation hint; a
    /// capacity of `0` yields a store that rejects every insertion.
    pub fn with_capacity(capacity: usize) -> Self {
        Self::with_capacity_and_max_keys(capacity, MAX_PSK_KEYS_PER_USER)
    }

    /// Create an empty store with an explicit capacity and per-user key limit.
    ///
    /// A `max_keys_per_user` of `0` is treated as `1` so every user always has
    /// a current key (`psk_keys` reports the limit via
    /// [`AuthStore::max_keys_per_user`]).
    pub fn with_capacity_and_max_keys(capacity: usize, max_keys_per_user: usize) -> Self {
        Self {
            entries: BTreeMap::new(),
            capacity,
            max_keys_per_user: max_keys_per_user.max(1),
            next_id: 1,
        }
    }

    /// Maximum number of users the store accepts.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Maximum number of keys kept per user (current plus previous keys).
    pub fn max_keys_per_user(&self) -> usize {
        self.max_keys_per_user
    }

    /// Allocate the next never-reused key id, failing explicitly on overflow.
    pub(super) fn allocate_key_id(&mut self) -> Result<PskKeyId, SecureError> {
        let next = self
            .next_id
            .checked_add(1)
            .ok_or(SecureError::PskKeyIdExhausted)?;
        let id = PskKeyId(self.next_id);
        self.next_id = next;
        Ok(id)
    }

    /// Insert a user with its 32-byte pre-shared secret as its initial current
    /// key.
    ///
    /// Fails with [`SecureError::InvalidUsername`] for an invalid username,
    /// [`SecureError::DuplicateUser`] if the username already exists (the
    /// existing keys are kept), [`SecureError::AuthStoreFull`] if a new user
    /// would exceed the capacity, or [`SecureError::PskKeyIdExhausted`] if the
    /// store-wide key id counter has overflowed. On any error the store is
    /// unchanged.
    pub fn insert(
        &mut self,
        username: &str,
        secret: [u8; AUTH_SECRET_LEN],
    ) -> Result<(), SecureError> {
        // Move the secret into zeroizing memory immediately so error paths
        // and the stored copy are both wiped on drop.
        let secret = Zeroizing::new(secret);
        validate_username(username)?;
        if self.entries.contains_key(username) {
            return Err(SecureError::DuplicateUser);
        }
        if self.entries.len() >= self.capacity {
            return Err(SecureError::AuthStoreFull {
                limit: self.capacity,
            });
        }
        let id = self.allocate_key_id()?;
        let mut keys = BTreeMap::new();
        keys.insert(id, secret);
        self.entries
            .insert(username.to_owned(), UserKeys { keys, current: id });
        Ok(())
    }

    /// Add a new PSK key for an existing user and make it the current key.
    ///
    /// The new key receives a fresh store-wide key id that is strictly greater
    /// than any id previously allocated; the previous current key remains
    /// stored as a previous key and stays valid until retired or the user is
    /// removed. Returns the new key's id.
    ///
    /// Errors (with the store unchanged):
    ///
    /// * [`SecureError::InvalidUsername`] for an invalid username.
    /// * [`SecureError::UnknownUser`] if `username` is not in the store.
    /// * [`SecureError::PskKeyLimitExceeded`] if the user already holds the
    ///   maximum number of keys; old keys are never dropped silently.
    /// * [`SecureError::PskKeyIdExhausted`] if the key id counter overflowed.
    pub fn rotate_psk(
        &mut self,
        username: &str,
        new_secret: [u8; AUTH_SECRET_LEN],
    ) -> Result<PskKeyId, SecureError> {
        let new_secret = Zeroizing::new(new_secret);
        validate_username(username)?;
        let key_count = self
            .entries
            .get(username)
            .map(|entry| entry.keys.len())
            .ok_or(SecureError::UnknownUser)?;
        if key_count >= self.max_keys_per_user {
            return Err(SecureError::PskKeyLimitExceeded {
                limit: self.max_keys_per_user,
            });
        }
        let id = self.allocate_key_id()?;
        let entry = self
            .entries
            .get_mut(username)
            .ok_or(SecureError::UnknownUser)?;
        entry.keys.insert(id, new_secret);
        entry.current = id;
        Ok(id)
    }

    /// Remove one previous key of `username`.
    ///
    /// Returns `Ok(true)` if `key_id` existed and was removed, and `Ok(false)`
    /// for an unknown user or an unknown key id. The current key can never be
    /// removed: passing the user's current key id, or the reserved id `0`
    /// ([`PskKeyId::CURRENT`]), fails with
    /// [`SecureError::CannotRetireCurrentPskKey`]. Removed secret bytes are
    /// wiped.
    pub fn retire_psk(&mut self, username: &str, key_id: PskKeyId) -> Result<bool, SecureError> {
        if key_id.is_current() {
            return Err(SecureError::CannotRetireCurrentPskKey);
        }
        let Some(entry) = self.entries.get_mut(username) else {
            return Ok(false);
        };
        if entry.current == key_id {
            return Err(SecureError::CannotRetireCurrentPskKey);
        }
        Ok(entry.keys.remove(&key_id).is_some())
    }

    /// List the key ids stored for `username` in ascending id order, marking
    /// which one is current.
    ///
    /// Returns an empty vector for an unknown user. Secret bytes are never
    /// exposed. At most one entry has `current == true`.
    pub fn psk_keys(&self, username: &str) -> Vec<PskKeyInfo> {
        match self.entries.get(username) {
            Some(entry) => entry
                .keys
                .keys()
                .map(|id| PskKeyInfo {
                    id: *id,
                    current: *id == entry.current,
                })
                .collect(),
            None => Vec::new(),
        }
    }

    /// Remove a user together with every PSK key it holds, returning `true`
    /// if it was present. Removed secret bytes are wiped. Key ids of removed
    /// users are never reused.
    pub fn remove(&mut self, username: &str) -> bool {
        self.entries.remove(username).is_some()
    }

    /// Number of stored users.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the store contains no users.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Resolve a client key selection to an actual stored key.
    ///
    /// `requested` of `0` selects the user's current key; a non-zero value
    /// selects exactly that key id (current or previous). Returns the resolved
    /// key id together with the secret, or `None` for an unknown user or an
    /// unknown/retired key id.
    pub(crate) fn resolve_key(
        &self,
        username: &str,
        requested: PskKeyId,
    ) -> Option<(PskKeyId, &[u8; AUTH_SECRET_LEN])> {
        let entry = self.entries.get(username)?;
        if requested.is_current() {
            let secret = entry.keys.get(&entry.current)?;
            Some((entry.current, &**secret))
        } else {
            entry
                .keys
                .get(&requested)
                .map(|secret| (requested, &**secret))
        }
    }
}

impl Default for AuthStore {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for AuthStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthStore")
            .field("len", &self.entries.len())
            .field("capacity", &self.capacity)
            .field("max_keys_per_user", &self.max_keys_per_user)
            .finish_non_exhaustive()
    }
}
