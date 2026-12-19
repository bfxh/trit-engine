//! Authentication: bounded credential stores, strict auth frame codec, and
//! the HMAC-SHA256 PSK / Argon2id password challenge-response handshakes.
//!
//! # Wire format (version 3)
//!
//! Every authentication frame is a two-byte little-endian body length followed
//! by a body:
//!
//! | field   | size | value |
//! |---------|------|-------|
//! | `len`   | 2    | body length in bytes, little-endian |
//! | `kind`  | 1    | see the table below |
//! | `ver`   | 1    | protocol version, always `3` |
//! | payload | n    | kind-specific fields |
//!
//! | kind | name | payload |
//! |------|------|---------|
//! | `1` | AuthHello | `method: u8` (`1` = PSK, `2` = password), `name_len: u8`, `name: [u8; name_len]`, `client_nonce: [u8; 32]`, `key_id: u32 LE` |
//! | `2` | Challenge | `key_id: u32 LE` (resolved PSK key id, or `0` for password), `server_nonce: [u8; 32]` |
//! | `3` | Response (PSK) | `mac: [u8; 32]` |
//! | `4` | Accept (PSK) | `server_mac: [u8; 32]` |
//! | `5` | AuthReject | `reason: u8` (always `1`, generic failure) |
//! | `6` | PasswordResponse | `password` bytes (the rest of the payload, 1..=128 bytes, valid UTF-8) |
//! | `7` | PasswordAccept | `status: u8` (always `1`), `server_nonce: [u8; 32]` |
//!
//! The total frame size, prefix included, must not exceed the configured
//! `max_auth_frame_bytes` (hard range 106..=512; 106 is the size of an
//! AuthHello carrying a 64-byte username and a key id). Declared lengths are
//! checked before any body buffer is allocated; truncation, trailing bytes,
//! unknown kinds, unsupported versions, unknown or mismatched methods, invalid
//! usernames, invalid password fields (empty, over 128 bytes, non-UTF-8),
//! non-zero `key_id` on a password Hello, and all-zero nonces are rejected
//! without panicking. The password field has no inner length prefix, so
//! trailing bytes after a PasswordResponse are simply part of the password and
//! are bounded by the frame and password caps and required to be UTF-8;
//! trailing bytes after the declared frame are rejected.
//!
//! Version `1` (no method byte) and version `2` (no `key_id` in AuthHello and
//! Challenge) frames are rejected with [`AuthError::UnsupportedVersion`].
//!
//! # PSK key ids and MAC inputs
//!
//! Every PSK [`AuthStore`] keeps per-user keys identified by a store-wide,
//! never-reused [`PskKeyId`] (`u32`, monotonically allocated starting at `1`
//! across all users; `0` is reserved in `AuthHello` to mean "the server's
//! current key" and is never a stored key id). `AuthHello` carries the
//! requested key id (`u32` LE): `0` selects the user's current key, a non-zero
//! value selects exactly that current or previous key.
//!
//! The server resolves the request to an actual key id and echoes it in the
//! `Challenge` together with the fresh `server_nonce` (password challenges
//! echo `0`). The client validates the echo: a request of `0` accepts any
//! non-zero resolved id and uses it for the MAC; a non-zero request requires
//! the echoed id to match exactly. The resolved id is bound into both MACs:
//!
//! ```text
//! context  = method (u8) || key_id (u32 LE) || name_len (u16 LE) || name (UTF-8)
//!            || client_nonce (32) || server_nonce (32)
//! client   = HMAC-SHA256(secret, "TRIT-AUTH-V3"        || context)
//! server   = HMAC-SHA256(secret, "TRIT-AUTH-ACCEPT-V3" || context)
//! ```
//!
//! The context binds the method byte, the actual resolved key id, the name,
//! and both nonces, and the two domains are separated, so a MAC computed for
//! one key/name/method/connection cannot be replayed for another. Verification
//! uses `hmac`'s `verify_slice`, which compares tags in constant time. Each
//! side contributes 32 bytes from `ring::rand::SystemRandom`, and an all-zero
//! nonce is rejected, so every connection uses fresh challenges and a recorded
//! exchange cannot be replayed.
//!
//! # PSK rotation and grace
//!
//! [`AuthStore::insert`] creates a user with its first key. Each
//! [`AuthStore::rotate_psk`] adds a new key (a fresh never-reused id) and makes
//! it the current key; the previous current key stays usable as a previous
//! key until it is retired with [`AuthStore::retire_psk`] or the user is
//! removed with [`AuthStore::remove`]. A user keeps at most
//! [`MAX_PSK_KEYS_PER_USER`] keys by default (configurable with
//! [`AuthStore::with_capacity_and_max_keys`]); a rotation beyond the limit
//! fails with [`SecureError::PskKeyLimitExceeded`] and leaves every existing
//! key unchanged (old keys are never silently dropped). The current key can
//! never be retired; the reserved id `0` is not a stored key and cannot be
//! retired either. [`AuthStore::psk_keys`] lists key ids and which one is
//! current without exposing secret bytes. Secret key material is kept in
//! zeroizing memory and wiped when a key is retired, replaced by a store
//! clone, or removed with its user.
//!
//! Old keys remain valid for new connections until retired/removed; existing
//! established connections are unaffected by any rotation because they are
//! already authenticated and hold no credential material. At the server level
//! [`crate::SecureServer`] rotates credentials with
//! [`crate::SecureServer::rotate_psk`] / [`crate::SecureServer::retire_psk`];
//! a connection whose handshake is already in flight keeps the auth snapshot
//! it started with.
//!
//! # Password flow
//!
//! Password authentication runs only inside the TLS session established by
//! [`crate::SecureConnector`] / [`crate::SecureServer`]; there is no plaintext
//! mode. The client proves its identity by sending the password bytes in a
//! `PasswordResponse` frame only after receiving the server's fresh
//! `Challenge`. Password Hellos must carry `key_id = 0` and the challenge
//! echoes `0`. The server verifies the password with Argon2id against the
//! stored PHC hash (performing an equivalent dummy verification for unknown
//! users and out-of-policy lengths) and answers with `PasswordAccept` echoing
//! the fresh `server_nonce`, or a generic `AuthReject`. The client accepts
//! only a `PasswordAccept` whose echoed nonce matches the challenge of this
//! connection; any other confirmation, a mismatched echo, or `AuthReject`
//! yields [`SecureError::AuthFailed`].
//!
//! `PasswordAccept` carries no reusable secret: the security of password
//! authentication rests on the TLS server authentication (certificate chain
//! and hostname verification, never skipped) combined with Argon2id password
//! verification on the server, and the echoed fresh nonce binds the accept to
//! this connection's challenge. The password itself is never logged, never
//! included in errors, and is sent only as TLS application data. Both sides
//! wrap password frames in `zeroize::Zeroizing` buffers.
//!
//! # Uniform failure
//!
//! The server sends a `Challenge` for every syntactically valid `AuthHello`
//! whose method it supports, whether or not the username exists; unknown
//! users, unknown or retired key ids, wrong secrets, and wrong passwords all
//! do the same class of verification work and receive the same fixed
//! `AuthReject` frame and [`SecureError::AuthFailed`]. For unknown users and
//! unknown/retired key ids the server still selects a plausible resolved key
//! id (the requested id, or a fixed non-zero placeholder when the client asked
//! for the current key) and performs one dummy HMAC-SHA256 verification with a
//! placeholder key, so failure work and response shape do not enumerate users
//! or key ids. An unsupported method is rejected with a generic `AuthReject`
//! before any `Challenge` and reported server-side as
//! [`AuthError::MethodMismatch`]. Frame/protocol violations (bad length, wrong
//! version, invalid username or password field, unexpected frame, timeout,
//! EOF) fail with the dedicated [`SecureError::Auth`] / [`SecureError::Io`]
//! errors and still never produce a connection.
//!
//! # Rate limiting
//!
//! The server-side entry point receives the peer IP address and the shared
//! [`RateLimiter`]. After a valid `AuthHello` names the user, the limiter is
//! checked for `(peer, Some(username))` *before* a `Challenge` is sent and
//! before any HMAC or Argon2id verification runs; a locked peer receives a
//! generic `AuthReject` and the server returns
//! [`SecureError::RateLimited`]. Failed handshakes are recorded against the
//! IP (and the username once known); successful authentication clears both
//! buckets.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use hmac::{Hmac, Mac};
use ring::rand::{SecureRandom, SystemRandom};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::error::{AuthError, SecureError};
use crate::password::{PasswordCredentials, PasswordStore, MAX_PASSWORD_BYTES};
use crate::rate_limit::RateLimiter;

/// Maximum username length in bytes.
pub const MAX_USERNAME_LEN: usize = 64;
/// Size of a pre-shared secret in bytes.
pub const AUTH_SECRET_LEN: usize = 32;
/// Default maximum number of users held by an [`AuthStore`] or
/// [`PasswordStore`].
pub const DEFAULT_MAX_USERS: usize = 1024;
/// Default maximum number of PSK keys kept per user (the current key plus up
/// to three previous keys during a grace period).
pub const MAX_PSK_KEYS_PER_USER: usize = 4;
/// Smallest accepted `max_auth_frame_bytes`: enough for an AuthHello carrying
/// a 64-byte username, its method byte, a 32-byte nonce, and a 4-byte key id.
pub const MIN_AUTH_FRAME_BYTES: usize =
    LENGTH_PREFIX_LEN + 4 + MAX_USERNAME_LEN + NONCE_LEN + KEY_ID_LEN;
/// Hard upper bound for `max_auth_frame_bytes`.
pub const MAX_AUTH_FRAME_BYTES: usize = 512;

const LENGTH_PREFIX_LEN: usize = 2;
const NONCE_LEN: usize = 32;
const MAC_LEN: usize = 32;
const KEY_ID_LEN: usize = 4;
const AUTH_VERSION: u8 = 3;
const METHOD_PSK: u8 = 1;
const METHOD_PASSWORD: u8 = 2;
const KIND_HELLO: u8 = 1;
const KIND_CHALLENGE: u8 = 2;
const KIND_RESPONSE: u8 = 3;
const KIND_ACCEPT: u8 = 4;
const KIND_REJECT: u8 = 5;
const KIND_PASSWORD_RESPONSE: u8 = 6;
const KIND_PASSWORD_ACCEPT: u8 = 7;
const AUTH_REJECT_GENERIC: u8 = 1;
const PASSWORD_ACCEPT_OK: u8 = 1;

const CLIENT_MAC_DOMAIN: &[u8] = b"TRIT-AUTH-V3";
const SERVER_MAC_DOMAIN: &[u8] = b"TRIT-AUTH-ACCEPT-V3";

/// Placeholder key used to keep the server's HMAC work identical for unknown
/// users; verification with it never authenticates a peer.
static DUMMY_SECRET: [u8; AUTH_SECRET_LEN] = [0u8; AUTH_SECRET_LEN];

type HmacSha256 = Hmac<Sha256>;

/// Check that `username` is 1..=64 bytes of ASCII `[A-Za-z0-9_.-]`.
///
/// Returns [`SecureError::InvalidUsername`] otherwise (empty, too long,
/// non-ASCII, whitespace, control characters or any other punctuation).
pub fn validate_username(username: &str) -> Result<(), SecureError> {
    let bytes = username.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_USERNAME_LEN {
        return Err(SecureError::InvalidUsername);
    }
    let allowed = bytes
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'));
    if allowed {
        Ok(())
    } else {
        Err(SecureError::InvalidUsername)
    }
}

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
struct UserKeys {
    keys: BTreeMap<PskKeyId, Zeroizing<[u8; AUTH_SECRET_LEN]>>,
    current: PskKeyId,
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
    entries: BTreeMap<String, UserKeys>,
    capacity: usize,
    max_keys_per_user: usize,
    next_id: u32,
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
    fn allocate_key_id(&mut self) -> Result<PskKeyId, SecureError> {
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

/// Client PSK credentials: a validated username, its 32-byte pre-shared
/// secret, and the key id to request from the server.
///
/// [`AuthCredentials::new`] requests the server's current key (`key_id = 0`,
/// [`PskKeyId::CURRENT`]). [`AuthCredentials::new_with_key_id`] pins the
/// request to one specific key id, which is how a client uses a previous key
/// during a rotation grace period. The server echoes the actual resolved key
/// id in its `Challenge`; the client validates it (`0` accepts any non-zero
/// current id, a non-zero request requires an exact match) and binds that id
/// into the MACs.
///
/// The secret is kept in zeroizing memory, is never exposed through `Debug`
/// or any accessor, and has no `Debug` implementation of its own.
pub struct AuthCredentials {
    username: String,
    secret: Zeroizing<[u8; AUTH_SECRET_LEN]>,
    key_id: PskKeyId,
}

impl AuthCredentials {
    /// Build credentials for `username` (validated with [`validate_username`])
    /// and a 32-byte pre-shared secret, requesting the server's current key
    /// (`key_id = 0`).
    pub fn new(username: &str, secret: [u8; AUTH_SECRET_LEN]) -> Result<Self, SecureError> {
        Self::new_with_key_id(username, secret, PskKeyId::CURRENT)
    }

    /// Build credentials that request one specific key id from the server.
    ///
    /// `key_id` of `0` ([`PskKeyId::CURRENT`]) asks for the server's current
    /// key; a non-zero id asks for exactly that stored key (current or a
    /// previous key kept during a rotation grace period).
    pub fn new_with_key_id(
        username: &str,
        secret: [u8; AUTH_SECRET_LEN],
        key_id: PskKeyId,
    ) -> Result<Self, SecureError> {
        validate_username(username)?;
        Ok(Self {
            username: username.to_owned(),
            secret: Zeroizing::new(secret),
            key_id,
        })
    }

    /// The authenticated username these credentials belong to.
    pub fn username(&self) -> &str {
        &self.username
    }

    /// The key id these credentials request (`0` = the server's current key).
    pub fn key_id(&self) -> PskKeyId {
        self.key_id
    }

    fn secret(&self) -> &[u8; AUTH_SECRET_LEN] {
        &self.secret
    }
}

impl fmt::Debug for AuthCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthCredentials")
            .field("username", &self.username)
            .field("key_id", &self.key_id)
            .field("secret", &"<redacted>")
            .finish()
    }
}

/// Server-side authentication configuration: which credential stores are
/// enabled for a [`crate::SecureServer`].
///
/// The stores are held behind `Arc` so a server can snapshot the current
/// configuration cheaply for each connection and swap it atomically with
/// [`crate::SecureServer::replace_auth`]. The server-level rotation methods
/// ([`crate::SecureServer::rotate_psk`], [`crate::SecureServer::retire_psk`],
/// [`crate::SecureServer::set_password`], [`crate::SecureServer::remove_password`])
/// clone the affected store copy-on-write and atomically install the updated
/// snapshot, so in-flight handshakes keep the snapshot they started with.
///
/// `Debug` only prints the redacted store summaries (counts and capacities).
#[derive(Clone, Debug)]
pub enum ServerAuth {
    /// PSK-only: clients must authenticate with the HMAC-SHA256
    /// challenge-response (`AuthHello` method `1`).
    Psk(Arc<AuthStore>),
    /// Password-only: clients must authenticate with Argon2id-verified
    /// passwords (`AuthHello` method `2`).
    Password(Arc<PasswordStore>),
    /// Either method is accepted; the `AuthHello` method byte selects the
    /// store and the rest of the handshake. A method that is enabled here can
    /// never fall back to the other store.
    PskOrPassword {
        /// Store used for PSK handshakes.
        psk: Arc<AuthStore>,
        /// Store used for password handshakes.
        password: Arc<PasswordStore>,
    },
}

impl ServerAuth {
    /// PSK-only authentication backed by `store`.
    pub fn psk(store: AuthStore) -> Self {
        Self::Psk(Arc::new(store))
    }

    /// Password-only authentication backed by `store`.
    pub fn password(store: PasswordStore) -> Self {
        Self::Password(Arc::new(store))
    }

    /// Accept both PSK and password authentication, each against its own
    /// store.
    pub fn psk_or_password(psk: AuthStore, password: PasswordStore) -> Self {
        Self::PskOrPassword {
            psk: Arc::new(psk),
            password: Arc::new(password),
        }
    }

    fn allows(&self, method: AuthMethod) -> bool {
        matches!(
            (self, method),
            (Self::Psk(_), AuthMethod::Psk)
                | (Self::Password(_), AuthMethod::Password)
                | (Self::PskOrPassword { .. }, _)
        )
    }

    fn expected_label(&self) -> &'static str {
        match self {
            Self::Psk(_) => "Psk",
            Self::Password(_) => "Password",
            Self::PskOrPassword { .. } => "Psk or Password",
        }
    }

    pub(crate) fn psk_store(&self) -> Option<&AuthStore> {
        match self {
            Self::Psk(store) => Some(store),
            Self::PskOrPassword { psk, .. } => Some(psk),
            Self::Password(_) => None,
        }
    }

    pub(crate) fn password_store(&self) -> Option<&PasswordStore> {
        match self {
            Self::Password(store) => Some(store),
            Self::PskOrPassword { password, .. } => Some(password),
            Self::Psk(_) => None,
        }
    }
}

impl From<AuthStore> for ServerAuth {
    fn from(store: AuthStore) -> Self {
        Self::psk(store)
    }
}

impl From<PasswordStore> for ServerAuth {
    fn from(store: PasswordStore) -> Self {
        Self::password(store)
    }
}

/// Authentication method selected by `AuthHello`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AuthMethod {
    Psk,
    Password,
}

impl AuthMethod {
    fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            METHOD_PSK => Some(Self::Psk),
            METHOD_PASSWORD => Some(Self::Password),
            _ => None,
        }
    }

    fn byte(self) -> u8 {
        match self {
            Self::Psk => METHOD_PSK,
            Self::Password => METHOD_PASSWORD,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Psk => "Psk",
            Self::Password => "Password",
        }
    }
}

/// One decoded authentication frame.
///
/// `PasswordResponse` holds the password bytes in a zeroizing buffer; its
/// `Debug` output is redacted and never shows the password.
#[derive(Clone)]
pub(crate) enum AuthFrame {
    Hello {
        method: AuthMethod,
        name: String,
        client_nonce: [u8; NONCE_LEN],
        key_id: PskKeyId,
    },
    Challenge {
        key_id: PskKeyId,
        server_nonce: [u8; NONCE_LEN],
    },
    Response {
        mac: [u8; MAC_LEN],
    },
    Accept {
        server_mac: [u8; MAC_LEN],
    },
    Reject,
    PasswordResponse {
        password: Zeroizing<Vec<u8>>,
    },
    PasswordAccept {
        server_nonce: [u8; NONCE_LEN],
    },
}

impl PartialEq for AuthFrame {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Hello {
                    method: m1,
                    name: n1,
                    client_nonce: c1,
                    key_id: k1,
                },
                Self::Hello {
                    method: m2,
                    name: n2,
                    client_nonce: c2,
                    key_id: k2,
                },
            ) => m1 == m2 && n1 == n2 && c1 == c2 && k1 == k2,
            (
                Self::Challenge {
                    key_id: k1,
                    server_nonce: a,
                },
                Self::Challenge {
                    key_id: k2,
                    server_nonce: b,
                },
            ) => k1 == k2 && a == b,
            (Self::Response { mac: a }, Self::Response { mac: b }) => a == b,
            (Self::Accept { server_mac: a }, Self::Accept { server_mac: b }) => a == b,
            (Self::Reject, Self::Reject) => true,
            (Self::PasswordResponse { password: a }, Self::PasswordResponse { password: b }) => {
                a.as_slice() == b.as_slice()
            }
            (
                Self::PasswordAccept { server_nonce: a },
                Self::PasswordAccept { server_nonce: b },
            ) => a == b,
            _ => false,
        }
    }
}

impl fmt::Debug for AuthFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hello {
                method,
                name,
                client_nonce,
                key_id,
            } => f
                .debug_struct("Hello")
                .field("method", method)
                .field("name", name)
                .field("client_nonce_len", &client_nonce.len())
                .field("key_id", key_id)
                .finish(),
            Self::Challenge {
                key_id,
                server_nonce,
            } => f
                .debug_struct("Challenge")
                .field("key_id", key_id)
                .field("server_nonce_len", &server_nonce.len())
                .finish(),
            Self::Response { mac } => f
                .debug_struct("Response")
                .field("mac_len", &mac.len())
                .finish(),
            Self::Accept { server_mac } => f
                .debug_struct("Accept")
                .field("server_mac_len", &server_mac.len())
                .finish(),
            Self::Reject => f.write_str("Reject"),
            Self::PasswordResponse { password } => f
                .debug_struct("PasswordResponse")
                .field("password", &"<redacted>")
                .field("len", &password.len())
                .finish(),
            Self::PasswordAccept { server_nonce } => f
                .debug_struct("PasswordAccept")
                .field("server_nonce_len", &server_nonce.len())
                .finish(),
        }
    }
}

impl AuthFrame {
    fn kind(&self) -> u8 {
        match self {
            Self::Hello { .. } => KIND_HELLO,
            Self::Challenge { .. } => KIND_CHALLENGE,
            Self::Response { .. } => KIND_RESPONSE,
            Self::Accept { .. } => KIND_ACCEPT,
            Self::Reject => KIND_REJECT,
            Self::PasswordResponse { .. } => KIND_PASSWORD_RESPONSE,
            Self::PasswordAccept { .. } => KIND_PASSWORD_ACCEPT,
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Hello { .. } => "AuthHello",
            Self::Challenge { .. } => "Challenge",
            Self::Response { .. } => "Response",
            Self::Accept { .. } => "Accept",
            Self::Reject => "AuthReject",
            Self::PasswordResponse { .. } => "PasswordResponse",
            Self::PasswordAccept { .. } => "PasswordAccept",
        }
    }
}

fn is_zero_nonce(nonce: &[u8; NONCE_LEN]) -> bool {
    nonce.iter().all(|&byte| byte == 0)
}

/// Encode a complete authentication frame (length prefix included).
///
/// The returned buffer is zeroized on drop so password frames do not leave
/// plaintext copies behind. Inputs built by the handshake are always valid;
/// the encoder is total so even a hand-built invalid frame cannot panic.
pub(crate) fn encode_auth_frame(frame: &AuthFrame) -> Zeroizing<Vec<u8>> {
    let mut body = Zeroizing::new(Vec::new());
    body.push(frame.kind());
    body.push(AUTH_VERSION);
    match frame {
        AuthFrame::Hello {
            method,
            name,
            client_nonce,
            key_id,
        } => {
            let name_bytes = name.as_bytes();
            body.push(method.byte());
            body.push(u8::try_from(name_bytes.len()).unwrap_or(u8::MAX));
            body.extend_from_slice(name_bytes);
            body.extend_from_slice(client_nonce);
            body.extend_from_slice(&key_id.0.to_le_bytes());
        }
        AuthFrame::Challenge {
            key_id,
            server_nonce,
        } => {
            body.extend_from_slice(&key_id.0.to_le_bytes());
            body.extend_from_slice(server_nonce);
        }
        AuthFrame::Response { mac } => body.extend_from_slice(mac),
        AuthFrame::Accept { server_mac } => body.extend_from_slice(server_mac),
        AuthFrame::Reject => body.push(AUTH_REJECT_GENERIC),
        AuthFrame::PasswordResponse { password } => body.extend_from_slice(password.as_slice()),
        AuthFrame::PasswordAccept { server_nonce } => {
            body.push(PASSWORD_ACCEPT_OK);
            body.extend_from_slice(server_nonce);
        }
    }
    let body_len = u16::try_from(body.len()).unwrap_or(u16::MAX);
    let mut out = Zeroizing::new(Vec::with_capacity(LENGTH_PREFIX_LEN + body.len()));
    out.extend_from_slice(&body_len.to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn parse_auth_body(body: &[u8]) -> Result<AuthFrame, AuthError> {
    if body.len() < 2 {
        return Err(AuthError::Truncated);
    }
    let kind = body[0];
    let version = body[1];
    if version != AUTH_VERSION {
        return Err(AuthError::UnsupportedVersion { found: version });
    }
    let payload = &body[2..];
    match kind {
        KIND_HELLO => {
            if payload.len() < 2 {
                return Err(AuthError::Truncated);
            }
            let method = AuthMethod::from_byte(payload[0])
                .ok_or(AuthError::UnknownMethod { method: payload[0] })?;
            let name_len = usize::from(payload[1]);
            if name_len == 0 || name_len > MAX_USERNAME_LEN {
                return Err(AuthError::InvalidName);
            }
            let rest = &payload[2..];
            let needed = name_len + NONCE_LEN + KEY_ID_LEN;
            if rest.len() < needed {
                return Err(AuthError::Truncated);
            }
            if rest.len() > needed {
                return Err(AuthError::TrailingBytes {
                    extra: rest.len() - needed,
                });
            }
            let name =
                std::str::from_utf8(&rest[..name_len]).map_err(|_| AuthError::InvalidName)?;
            validate_username(name).map_err(|_| AuthError::InvalidName)?;
            let mut client_nonce = [0u8; NONCE_LEN];
            client_nonce.copy_from_slice(&rest[name_len..name_len + NONCE_LEN]);
            if is_zero_nonce(&client_nonce) {
                return Err(AuthError::InvalidNonce);
            }
            let key_offset = name_len + NONCE_LEN;
            let key_id = PskKeyId(u32::from_le_bytes([
                rest[key_offset],
                rest[key_offset + 1],
                rest[key_offset + 2],
                rest[key_offset + 3],
            ]));
            // Password hellos never select a PSK key; a non-zero selector is
            // a malformed frame rather than something ignored.
            if method == AuthMethod::Password && !key_id.is_current() {
                return Err(AuthError::MalformedFrame);
            }
            Ok(AuthFrame::Hello {
                method,
                name: name.to_owned(),
                client_nonce,
                key_id,
            })
        }
        KIND_CHALLENGE => {
            let needed = KEY_ID_LEN + NONCE_LEN;
            if payload.len() < needed {
                return Err(AuthError::Truncated);
            }
            if payload.len() > needed {
                return Err(AuthError::TrailingBytes {
                    extra: payload.len() - needed,
                });
            }
            let key_id = PskKeyId(u32::from_le_bytes([
                payload[0], payload[1], payload[2], payload[3],
            ]));
            let mut server_nonce = [0u8; NONCE_LEN];
            server_nonce.copy_from_slice(&payload[KEY_ID_LEN..needed]);
            if is_zero_nonce(&server_nonce) {
                return Err(AuthError::InvalidNonce);
            }
            Ok(AuthFrame::Challenge {
                key_id,
                server_nonce,
            })
        }
        KIND_RESPONSE => Ok(AuthFrame::Response {
            mac: parse_mac(payload)?,
        }),
        KIND_ACCEPT => Ok(AuthFrame::Accept {
            server_mac: parse_mac(payload)?,
        }),
        KIND_REJECT => {
            if payload.is_empty() {
                return Err(AuthError::Truncated);
            }
            if payload.len() > 1 {
                return Err(AuthError::TrailingBytes {
                    extra: payload.len() - 1,
                });
            }
            if payload[0] != AUTH_REJECT_GENERIC {
                return Err(AuthError::MalformedFrame);
            }
            Ok(AuthFrame::Reject)
        }
        KIND_PASSWORD_RESPONSE => {
            if payload.is_empty() {
                return Err(AuthError::Truncated);
            }
            if payload.len() > MAX_PASSWORD_BYTES {
                return Err(AuthError::InvalidPassword);
            }
            std::str::from_utf8(payload).map_err(|_| AuthError::InvalidPassword)?;
            Ok(AuthFrame::PasswordResponse {
                password: Zeroizing::new(payload.to_vec()),
            })
        }
        KIND_PASSWORD_ACCEPT => {
            let needed = 1 + NONCE_LEN;
            if payload.len() < needed {
                return Err(AuthError::Truncated);
            }
            if payload.len() > needed {
                return Err(AuthError::TrailingBytes {
                    extra: payload.len() - needed,
                });
            }
            if payload[0] != PASSWORD_ACCEPT_OK {
                return Err(AuthError::MalformedFrame);
            }
            let mut server_nonce = [0u8; NONCE_LEN];
            server_nonce.copy_from_slice(&payload[1..needed]);
            if is_zero_nonce(&server_nonce) {
                return Err(AuthError::InvalidNonce);
            }
            Ok(AuthFrame::PasswordAccept { server_nonce })
        }
        _ => Err(AuthError::InvalidKind { kind }),
    }
}

fn parse_mac(payload: &[u8]) -> Result<[u8; MAC_LEN], AuthError> {
    if payload.len() < MAC_LEN {
        return Err(AuthError::Truncated);
    }
    if payload.len() > MAC_LEN {
        return Err(AuthError::TrailingBytes {
            extra: payload.len() - MAC_LEN,
        });
    }
    let mut mac = [0u8; MAC_LEN];
    mac.copy_from_slice(payload);
    Ok(mac)
}

/// Decode exactly one authentication frame from a complete byte slice.
///
/// The checked length covers the length prefix. A declared frame over
/// `max_frame_bytes` is rejected before anything else is inspected; trailing
/// bytes after the declared frame are rejected.
#[cfg(test)]
pub(crate) fn decode_auth_frame(
    bytes: &[u8],
    max_frame_bytes: usize,
) -> Result<AuthFrame, AuthError> {
    if bytes.len() < LENGTH_PREFIX_LEN {
        return Err(AuthError::Truncated);
    }
    let body_len = usize::from(u16::from_le_bytes([bytes[0], bytes[1]]));
    let total = LENGTH_PREFIX_LEN + body_len;
    if total > max_frame_bytes {
        return Err(AuthError::FrameTooLarge {
            len: total,
            limit: max_frame_bytes,
        });
    }
    if bytes.len() < total {
        return Err(AuthError::Truncated);
    }
    if bytes.len() > total {
        return Err(AuthError::TrailingBytes {
            extra: bytes.len() - total,
        });
    }
    parse_auth_body(&bytes[LENGTH_PREFIX_LEN..total])
}

/// Read one length-prefixed authentication frame from `reader`.
///
/// `Ok(None)` means a clean EOF exactly at a frame boundary. The declared body
/// length is validated against `max_frame_bytes` before the body buffer is
/// allocated. Clean EOF is only reported before the first byte of a frame;
/// EOF inside the prefix or body is [`AuthError::Truncated`].
pub(crate) fn read_auth_frame<R: Read>(
    reader: &mut R,
    max_frame_bytes: usize,
) -> Result<Option<AuthFrame>, AuthError> {
    let mut prefix = [0u8; LENGTH_PREFIX_LEN];
    let mut filled = 0;
    while filled < LENGTH_PREFIX_LEN {
        match reader.read(&mut prefix[filled..]) {
            Ok(0) => {
                return if filled == 0 {
                    Ok(None)
                } else {
                    Err(AuthError::Truncated)
                };
            }
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(AuthError::Io(error)),
        }
    }
    let body_len = usize::from(u16::from_le_bytes(prefix));
    let total = LENGTH_PREFIX_LEN + body_len;
    if total > max_frame_bytes {
        return Err(AuthError::FrameTooLarge {
            len: total,
            limit: max_frame_bytes,
        });
    }
    let mut body = Zeroizing::new(vec![0u8; body_len]);
    let mut filled = 0;
    while filled < body_len {
        match reader.read(&mut body[filled..]) {
            Ok(0) => return Err(AuthError::Truncated),
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(AuthError::Io(error)),
        }
    }
    parse_auth_body(body.as_slice()).map(Some)
}

/// Encode one authentication frame, write all of it, and flush.
pub(crate) fn write_auth_frame<W: Write>(
    writer: &mut W,
    frame: &AuthFrame,
) -> Result<(), AuthError> {
    let bytes = encode_auth_frame(frame);
    writer.write_all(bytes.as_slice()).map_err(AuthError::Io)?;
    writer.flush().map_err(AuthError::Io)?;
    Ok(())
}

fn auth_context(
    method: AuthMethod,
    key_id: PskKeyId,
    name: &str,
    client_nonce: &[u8; NONCE_LEN],
    server_nonce: &[u8; NONCE_LEN],
) -> Result<Vec<u8>, SecureError> {
    let name_bytes = name.as_bytes();
    let name_len = u16::try_from(name_bytes.len()).map_err(|_| SecureError::InvalidUsername)?;
    let mut context = Vec::with_capacity(1 + KEY_ID_LEN + 2 + name_bytes.len() + NONCE_LEN * 2);
    context.push(method.byte());
    context.extend_from_slice(&key_id.0.to_le_bytes());
    context.extend_from_slice(&name_len.to_le_bytes());
    context.extend_from_slice(name_bytes);
    context.extend_from_slice(client_nonce);
    context.extend_from_slice(server_nonce);
    Ok(context)
}

fn compute_mac(
    secret: &[u8; AUTH_SECRET_LEN],
    domain: &[u8],
    context: &[u8],
) -> Result<[u8; MAC_LEN], SecureError> {
    let mut mac = HmacSha256::new_from_slice(secret)
        .map_err(|_| SecureError::Crypto("HMAC key setup failed".to_owned()))?;
    mac.update(domain);
    mac.update(context);
    let tag = mac.finalize().into_bytes();
    let mut out = [0u8; MAC_LEN];
    out.copy_from_slice(&tag);
    Ok(out)
}

fn verify_tag(
    secret: &[u8; AUTH_SECRET_LEN],
    domain: &[u8],
    context: &[u8],
    provided: &[u8; MAC_LEN],
) -> Result<bool, SecureError> {
    let mut mac = HmacSha256::new_from_slice(secret)
        .map_err(|_| SecureError::Crypto("HMAC key setup failed".to_owned()))?;
    mac.update(domain);
    mac.update(context);
    // `verify_slice` compares the tag in constant time via `subtle`.
    Ok(mac.verify_slice(provided).is_ok())
}

/// Client proof: `HMAC-SHA256(secret, "TRIT-AUTH-V3" || context)` where the
/// context binds the method byte, resolved key id, name, and both nonces.
pub(crate) fn client_mac(
    secret: &[u8; AUTH_SECRET_LEN],
    method: AuthMethod,
    key_id: PskKeyId,
    name: &str,
    client_nonce: &[u8; NONCE_LEN],
    server_nonce: &[u8; NONCE_LEN],
) -> Result<[u8; MAC_LEN], SecureError> {
    let context = auth_context(method, key_id, name, client_nonce, server_nonce)?;
    compute_mac(secret, CLIENT_MAC_DOMAIN, &context)
}

/// Server confirmation: `HMAC-SHA256(secret, "TRIT-AUTH-ACCEPT-V3" || context)`
/// with the same context binding.
pub(crate) fn server_mac(
    secret: &[u8; AUTH_SECRET_LEN],
    method: AuthMethod,
    key_id: PskKeyId,
    name: &str,
    client_nonce: &[u8; NONCE_LEN],
    server_nonce: &[u8; NONCE_LEN],
) -> Result<[u8; MAC_LEN], SecureError> {
    let context = auth_context(method, key_id, name, client_nonce, server_nonce)?;
    compute_mac(secret, SERVER_MAC_DOMAIN, &context)
}

fn verify_client_mac(
    secret: &[u8; AUTH_SECRET_LEN],
    method: AuthMethod,
    key_id: PskKeyId,
    name: &str,
    client_nonce: &[u8; NONCE_LEN],
    server_nonce: &[u8; NONCE_LEN],
    provided: &[u8; MAC_LEN],
) -> Result<bool, SecureError> {
    let context = auth_context(method, key_id, name, client_nonce, server_nonce)?;
    verify_tag(secret, CLIENT_MAC_DOMAIN, &context, provided)
}

fn verify_server_mac(
    secret: &[u8; AUTH_SECRET_LEN],
    method: AuthMethod,
    key_id: PskKeyId,
    name: &str,
    client_nonce: &[u8; NONCE_LEN],
    server_nonce: &[u8; NONCE_LEN],
    provided: &[u8; MAC_LEN],
) -> Result<bool, SecureError> {
    let context = auth_context(method, key_id, name, client_nonce, server_nonce)?;
    verify_tag(secret, SERVER_MAC_DOMAIN, &context, provided)
}

fn random_nonce(random: &SystemRandom) -> Result<[u8; NONCE_LEN], SecureError> {
    let mut nonce = [0u8; NONCE_LEN];
    random
        .fill(&mut nonce)
        .map_err(|_| SecureError::Crypto("system random source failed".to_owned()))?;
    if is_zero_nonce(&nonce) {
        return Err(SecureError::Crypto(
            "system random source returned an all-zero nonce".to_owned(),
        ));
    }
    Ok(nonce)
}

fn read_expected<S: Read>(
    stream: &mut S,
    max_frame_bytes: usize,
) -> Result<AuthFrame, SecureError> {
    match read_auth_frame(stream, max_frame_bytes).map_err(SecureError::Auth)? {
        Some(frame) => Ok(frame),
        None => Err(SecureError::Auth(AuthError::UnexpectedEof)),
    }
}

fn unexpected_frame(expected: &'static str, found: &AuthFrame) -> SecureError {
    SecureError::Auth(AuthError::UnexpectedFrame {
        expected,
        found: found.name(),
    })
}

/// Validate the key id a server echoed in `Challenge` for a PSK request.
///
/// A request of `0` (current key) accepts any non-zero resolved id; a
/// non-zero request requires an exact match. Mismatches (including `0` when a
/// current key was requested) fail with [`SecureError::AuthFailed`].
fn resolve_challenge_key_id(
    requested: PskKeyId,
    echoed: PskKeyId,
) -> Result<PskKeyId, SecureError> {
    let valid = if requested.is_current() {
        !echoed.is_current()
    } else {
        echoed == requested
    };
    if valid {
        Ok(echoed)
    } else {
        Err(SecureError::AuthFailed)
    }
}

/// Client half of PSK authentication, run on a TLS stream whose handshake has
/// already completed.
///
/// Sends AuthHello (method PSK, requested key id from the credentials),
/// expects Challenge, validates the resolved key id echoed by the server,
/// sends Response bound to that key id, then requires either a valid Accept
/// (proving the server knows the same secret for the same resolved key id) or
/// a generic AuthReject. Returns the authenticated username only after the
/// server's MAC has been verified.
pub(crate) fn authenticate_client_psk<S: Read + Write>(
    stream: &mut S,
    creds: &AuthCredentials,
    max_auth_frame_bytes: usize,
) -> Result<String, SecureError> {
    let random = SystemRandom::new();
    let client_nonce = random_nonce(&random)?;
    let requested_key_id = creds.key_id();
    write_auth_frame(
        stream,
        &AuthFrame::Hello {
            method: AuthMethod::Psk,
            name: creds.username().to_owned(),
            client_nonce,
            key_id: requested_key_id,
        },
    )
    .map_err(SecureError::Auth)?;

    let (resolved_key_id, server_nonce) = match read_expected(stream, max_auth_frame_bytes)? {
        AuthFrame::Challenge {
            key_id,
            server_nonce,
        } => (
            resolve_challenge_key_id(requested_key_id, key_id)?,
            server_nonce,
        ),
        // A server that does not accept this method rejects before Challenge.
        AuthFrame::Reject => return Err(SecureError::AuthFailed),
        other => return Err(unexpected_frame("Challenge", &other)),
    };

    let mac = client_mac(
        creds.secret(),
        AuthMethod::Psk,
        resolved_key_id,
        creds.username(),
        &client_nonce,
        &server_nonce,
    )?;
    write_auth_frame(stream, &AuthFrame::Response { mac }).map_err(SecureError::Auth)?;

    match read_expected(stream, max_auth_frame_bytes)? {
        AuthFrame::Accept { server_mac } => {
            let confirmed = verify_server_mac(
                creds.secret(),
                AuthMethod::Psk,
                resolved_key_id,
                creds.username(),
                &client_nonce,
                &server_nonce,
                &server_mac,
            )?;
            if confirmed {
                Ok(creds.username().to_owned())
            } else {
                Err(SecureError::AuthFailed)
            }
        }
        AuthFrame::Reject => Err(SecureError::AuthFailed),
        other => Err(unexpected_frame("Accept or AuthReject", &other)),
    }
}

/// Client half of password authentication, run on a TLS stream whose
/// handshake has already completed.
///
/// Sends AuthHello (method password, key id `0`), expects Challenge (which
/// must echo key id `0`), sends the password in a PasswordResponse frame, then
/// requires either a PasswordAccept echoing the challenge nonce of this
/// connection or a generic AuthReject. Returns the authenticated username only
/// after the echoed accept has been checked.
pub(crate) fn authenticate_client_password<S: Read + Write>(
    stream: &mut S,
    creds: &PasswordCredentials,
    max_auth_frame_bytes: usize,
) -> Result<String, SecureError> {
    let random = SystemRandom::new();
    let client_nonce = random_nonce(&random)?;
    write_auth_frame(
        stream,
        &AuthFrame::Hello {
            method: AuthMethod::Password,
            name: creds.username().to_owned(),
            client_nonce,
            key_id: PskKeyId::CURRENT,
        },
    )
    .map_err(SecureError::Auth)?;

    let server_nonce = match read_expected(stream, max_auth_frame_bytes)? {
        AuthFrame::Challenge {
            key_id,
            server_nonce,
        } => {
            if !key_id.is_current() {
                return Err(SecureError::Auth(AuthError::MalformedFrame));
            }
            server_nonce
        }
        AuthFrame::Reject => return Err(SecureError::AuthFailed),
        other => return Err(unexpected_frame("Challenge", &other)),
    };

    write_auth_frame(
        stream,
        &AuthFrame::PasswordResponse {
            password: Zeroizing::new(creds.password().to_vec()),
        },
    )
    .map_err(SecureError::Auth)?;

    match read_expected(stream, max_auth_frame_bytes)? {
        AuthFrame::PasswordAccept {
            server_nonce: echoed,
        } => {
            if echoed == server_nonce {
                Ok(creds.username().to_owned())
            } else {
                // The accept is not bound to this connection's challenge.
                Err(SecureError::AuthFailed)
            }
        }
        AuthFrame::Reject => Err(SecureError::AuthFailed),
        other => Err(unexpected_frame("PasswordAccept or AuthReject", &other)),
    }
}

fn lock_limiter(limiter: &Mutex<RateLimiter>) -> MutexGuard<'_, RateLimiter> {
    limiter
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn record_auth_failure(limiter: &Mutex<RateLimiter>, peer: IpAddr, username: Option<&str>) {
    let now = Instant::now();
    lock_limiter(limiter).record_failure(peer, username, now);
}

fn record_auth_success(limiter: &Mutex<RateLimiter>, peer: IpAddr, username: &str) {
    let now = Instant::now();
    lock_limiter(limiter).record_success(peer, Some(username), now);
}

/// Server half of authentication, run on a TLS stream whose handshake has
/// already completed.
///
/// Reads AuthHello, rejects methods not enabled by `auth`, checks the peer
/// and username against `limiter` *before* sending a Challenge or running any
/// verification, and then runs the PSK or password exchange selected by the
/// Hello method. Every failure except the pre-verification rate-limit
/// rejection is recorded against the peer IP (and the username once known);
/// success clears both buckets.
///
/// Unknown users, unknown or retired key ids, and wrong credentials receive
/// the same fixed `AuthReject` frame and [`SecureError::AuthFailed`], and do
/// the same class of verification work (one dummy HMAC-SHA256 or Argon2id
/// verification).
pub(crate) fn authenticate_server<S: Read + Write>(
    stream: &mut S,
    auth: &ServerAuth,
    max_auth_frame_bytes: usize,
    limiter: &Mutex<RateLimiter>,
    peer: IpAddr,
) -> Result<String, SecureError> {
    let mut tracked: Option<String> = None;
    let result = authenticate_server_inner(
        stream,
        auth,
        max_auth_frame_bytes,
        limiter,
        peer,
        &mut tracked,
    );
    match &result {
        Ok(username) => record_auth_success(limiter, peer, username),
        Err(SecureError::RateLimited { .. }) => {
            // Already locked out by check(); do not extend the lockout.
        }
        Err(_) => record_auth_failure(limiter, peer, tracked.as_deref()),
    }
    result
}

fn authenticate_server_inner<S: Read + Write>(
    stream: &mut S,
    auth: &ServerAuth,
    max_auth_frame_bytes: usize,
    limiter: &Mutex<RateLimiter>,
    peer: IpAddr,
    tracked: &mut Option<String>,
) -> Result<String, SecureError> {
    let (method, name, client_nonce, requested_key_id) =
        match read_expected(stream, max_auth_frame_bytes)? {
            AuthFrame::Hello {
                method,
                name,
                client_nonce,
                key_id,
            } => (method, name, client_nonce, key_id),
            other => return Err(unexpected_frame("AuthHello", &other)),
        };
    *tracked = Some(name.clone());

    if !auth.allows(method) {
        let _ = write_auth_frame(stream, &AuthFrame::Reject);
        return Err(SecureError::Auth(AuthError::MethodMismatch {
            expected: auth.expected_label(),
            requested: method.label(),
        }));
    }

    // Check the limiter after the username is known and before any Challenge,
    // HMAC, or Argon2id work. This keeps locked-out peers from costing CPU.
    {
        let now = Instant::now();
        let verdict = lock_limiter(limiter).check(peer, Some(&name), now);
        if let Err(limited) = verdict {
            let _ = write_auth_frame(stream, &AuthFrame::Reject);
            return Err(SecureError::RateLimited {
                retry_after: limited.retry_after,
            });
        }
    }

    let random = SystemRandom::new();
    let server_nonce = random_nonce(&random)?;

    match method {
        AuthMethod::Psk => {
            let Some(psk) = auth.psk_store() else {
                // Unreachable: `allows(Psk)` guarantees a PSK store. Kept as a
                // defensive generic reject rather than a panic.
                let _ = write_auth_frame(stream, &AuthFrame::Reject);
                return Err(SecureError::AuthFailed);
            };
            // Resolve the requested key (0 = current). Unknown users and
            // unknown/retired key ids still receive a plausible resolved key
            // id and one dummy HMAC verification so failure work and response
            // shape do not enumerate users or key versions.
            let resolved = psk.resolve_key(&name, requested_key_id);
            let resolved_key_id = match &resolved {
                Some((id, _)) => *id,
                None if requested_key_id.is_current() => PskKeyId(1),
                None => requested_key_id,
            };
            write_auth_frame(
                stream,
                &AuthFrame::Challenge {
                    key_id: resolved_key_id,
                    server_nonce,
                },
            )
            .map_err(SecureError::Auth)?;

            let mac = match read_expected(stream, max_auth_frame_bytes)? {
                AuthFrame::Response { mac } => mac,
                other => return Err(unexpected_frame("Response", &other)),
            };
            let verification_key = resolved
                .as_ref()
                .map(|(_, secret)| *secret)
                .unwrap_or(&DUMMY_SECRET);
            let verified = verify_client_mac(
                verification_key,
                AuthMethod::Psk,
                resolved_key_id,
                &name,
                &client_nonce,
                &server_nonce,
                &mac,
            )?;
            let accepted = resolved.filter(|_| verified);
            let Some((accepted_key_id, secret)) = accepted else {
                // Best-effort generic reject; the connection is dropped either way.
                let _ = write_auth_frame(stream, &AuthFrame::Reject);
                return Err(SecureError::AuthFailed);
            };

            let server_tag = server_mac(
                secret,
                AuthMethod::Psk,
                accepted_key_id,
                &name,
                &client_nonce,
                &server_nonce,
            )?;
            write_auth_frame(
                stream,
                &AuthFrame::Accept {
                    server_mac: server_tag,
                },
            )
            .map_err(SecureError::Auth)?;
            Ok(name)
        }
        AuthMethod::Password => {
            // Password challenges echo the reserved key id 0.
            write_auth_frame(
                stream,
                &AuthFrame::Challenge {
                    key_id: PskKeyId::CURRENT,
                    server_nonce,
                },
            )
            .map_err(SecureError::Auth)?;
            let password = match read_expected(stream, max_auth_frame_bytes)? {
                AuthFrame::PasswordResponse { password } => password,
                other => return Err(unexpected_frame("PasswordResponse", &other)),
            };
            let Some(store) = auth.password_store() else {
                // Unreachable: `allows(Password)` guarantees a password store.
                let _ = write_auth_frame(stream, &AuthFrame::Reject);
                return Err(SecureError::AuthFailed);
            };
            // One Argon2id verification runs for every known and unknown user
            // (dummy hash for unknown users / out-of-policy lengths).
            if !store.verify_password_bytes(&name, &password) {
                let _ = write_auth_frame(stream, &AuthFrame::Reject);
                return Err(SecureError::AuthFailed);
            }
            // The fresh challenge nonce is echoed so the client can bind the
            // accept to this connection. No reusable secret is sent.
            write_auth_frame(stream, &AuthFrame::PasswordAccept { server_nonce })
                .map_err(SecureError::Auth)?;
            Ok(name)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::password::{PasswordHasherConfig, PasswordPolicy};
    use crate::rate_limit::RateLimitConfig;
    use std::net::Ipv4Addr;
    use std::time::Duration;

    const SECRET_A: [u8; AUTH_SECRET_LEN] = [0x11; AUTH_SECRET_LEN];
    const SECRET_B: [u8; AUTH_SECRET_LEN] = [0x22; AUTH_SECRET_LEN];

    struct MockStream {
        input: io::Cursor<Vec<u8>>,
        output: Vec<u8>,
    }

    impl MockStream {
        fn new(input: Vec<u8>) -> Self {
            Self {
                input: io::Cursor::new(input),
                output: Vec::new(),
            }
        }

        fn frames(&self) -> Vec<AuthFrame> {
            let mut cursor = io::Cursor::new(self.output.clone());
            let mut frames = Vec::new();
            while let Some(frame) =
                read_auth_frame(&mut cursor, MAX_AUTH_FRAME_BYTES).expect("output frame parses")
            {
                frames.push(frame);
            }
            frames
        }
    }

    impl Read for MockStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.input.read(buf)
        }
    }

    impl Write for MockStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.output.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn encode(frame: &AuthFrame) -> Vec<u8> {
        encode_auth_frame(frame).to_vec()
    }

    fn raw_frame(kind: u8, version: u8, payload: &[u8]) -> Vec<u8> {
        let mut body = vec![kind, version];
        body.extend_from_slice(payload);
        let mut out = Vec::new();
        out.extend_from_slice(&(body.len() as u16).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    fn hello_payload_with_key_id(
        method: u8,
        name: &[u8],
        nonce: &[u8; NONCE_LEN],
        key_id: PskKeyId,
    ) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.push(method);
        payload.push(name.len() as u8);
        payload.extend_from_slice(name);
        payload.extend_from_slice(nonce);
        payload.extend_from_slice(&key_id.0.to_le_bytes());
        payload
    }

    fn hello_payload(method: u8, name: &[u8], nonce: &[u8; NONCE_LEN]) -> Vec<u8> {
        hello_payload_with_key_id(method, name, nonce, PskKeyId::CURRENT)
    }

    fn nonce(seed: u8) -> [u8; NONCE_LEN] {
        [seed; NONCE_LEN]
    }

    fn test_peer() -> IpAddr {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    }

    fn test_limiter() -> Mutex<RateLimiter> {
        Mutex::new(RateLimiter::new(RateLimitConfig::default()).expect("default rate limit config"))
    }

    fn test_limiter_high() -> Mutex<RateLimiter> {
        let config = RateLimitConfig {
            max_failures: 100_000,
            ..RateLimitConfig::default()
        };
        Mutex::new(RateLimiter::new(config).expect("high rate limit config"))
    }

    fn psk_auth(entries: &[(&str, [u8; AUTH_SECRET_LEN])]) -> ServerAuth {
        let mut store = AuthStore::new();
        for (name, secret) in entries {
            store.insert(name, *secret).expect("insert user");
        }
        ServerAuth::psk(store)
    }

    fn test_password_policy() -> PasswordPolicy {
        PasswordPolicy {
            min_bytes: 8,
            max_bytes: 128,
            hasher: PasswordHasherConfig::new(8, 1, 1),
        }
    }

    fn password_auth(entries: &[(&str, &str)]) -> ServerAuth {
        let mut store = PasswordStore::with_policy(test_password_policy()).expect("store");
        for (name, password) in entries {
            store.set_password(name, password).expect("set password");
        }
        ServerAuth::password(store)
    }

    fn run_server(
        stream: &mut MockStream,
        auth: &ServerAuth,
        limiter: &Mutex<RateLimiter>,
    ) -> Result<String, SecureError> {
        authenticate_server(stream, auth, MAX_AUTH_FRAME_BYTES, limiter, test_peer())
    }

    #[test]
    fn valid_frames_roundtrip() {
        let hello = AuthFrame::Hello {
            method: AuthMethod::Psk,
            name: "alice-1._x".to_owned(),
            client_nonce: nonce(7),
            key_id: PskKeyId(42),
        };
        let hello_password = AuthFrame::Hello {
            method: AuthMethod::Password,
            name: "bob".to_owned(),
            client_nonce: nonce(8),
            key_id: PskKeyId::CURRENT,
        };
        let challenge = AuthFrame::Challenge {
            key_id: PskKeyId(42),
            server_nonce: nonce(9),
        };
        let response = AuthFrame::Response { mac: [0x33; 32] };
        let accept = AuthFrame::Accept {
            server_mac: [0x44; 32],
        };
        let reject = AuthFrame::Reject;
        let password_response = AuthFrame::PasswordResponse {
            password: Zeroizing::new(b"correct horse battery".to_vec()),
        };
        let password_accept = AuthFrame::PasswordAccept {
            server_nonce: nonce(10),
        };
        for frame in [
            &hello,
            &hello_password,
            &challenge,
            &response,
            &accept,
            &reject,
            &password_response,
            &password_accept,
        ] {
            let bytes = encode(frame);
            assert!(bytes.len() <= MAX_AUTH_FRAME_BYTES);
            assert_eq!(
                decode_auth_frame(&bytes, MAX_AUTH_FRAME_BYTES).unwrap(),
                *frame
            );
            let mut cursor = io::Cursor::new(bytes);
            assert_eq!(
                read_auth_frame(&mut cursor, MAX_AUTH_FRAME_BYTES).unwrap(),
                Some(frame.clone())
            );
            assert_eq!(
                read_auth_frame(&mut cursor, MAX_AUTH_FRAME_BYTES).unwrap(),
                None
            );
        }
        let mut sink = Vec::new();
        write_auth_frame(&mut sink, &hello).unwrap();
        assert_eq!(sink, encode(&hello));

        // The Hello/Challenge Debug output prints the key id but no secrets.
        let debug = format!("{hello:?}");
        assert!(debug.contains("key_id: PskKeyId(42)"));
        assert!(!debug.contains("a1a1"));

        // Password frames never print the password.
        let debug = format!("{password_response:?}");
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains("correct horse"));
        assert!(!debug.contains("battery"));
    }

    #[test]
    fn empty_stream_is_clean_eof_only_at_boundary() {
        let mut cursor = io::Cursor::new(Vec::new());
        assert_eq!(
            read_auth_frame(&mut cursor, MAX_AUTH_FRAME_BYTES).unwrap(),
            None
        );
    }

    #[test]
    fn truncated_frames_are_rejected() {
        let hello = encode(&AuthFrame::Hello {
            method: AuthMethod::Psk,
            name: "alice".to_owned(),
            client_nonce: nonce(1),
            key_id: PskKeyId(7),
        });
        assert!(matches!(
            decode_auth_frame(&[], MAX_AUTH_FRAME_BYTES),
            Err(AuthError::Truncated)
        ));
        assert!(matches!(
            decode_auth_frame(&hello[..1], MAX_AUTH_FRAME_BYTES),
            Err(AuthError::Truncated)
        ));
        for cut in 2..hello.len() {
            assert!(
                matches!(
                    decode_auth_frame(&hello[..cut], MAX_AUTH_FRAME_BYTES),
                    Err(AuthError::Truncated)
                ),
                "cut at {cut}"
            );
            let mut cursor = io::Cursor::new(hello[..cut].to_vec());
            let result = read_auth_frame(&mut cursor, MAX_AUTH_FRAME_BYTES);
            assert!(
                matches!(result, Err(AuthError::Truncated)),
                "read cut at {cut}"
            );
        }
        // A body shorter than the fixed header.
        let mut short = Vec::new();
        short.extend_from_slice(&1u16.to_le_bytes());
        short.push(KIND_CHALLENGE);
        assert!(matches!(
            decode_auth_frame(&short, MAX_AUTH_FRAME_BYTES),
            Err(AuthError::Truncated)
        ));
        // Empty nonce is not accepted as a Challenge.
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(KIND_CHALLENGE, AUTH_VERSION, &[]),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::Truncated)
        ));
        // A Challenge needs the 4-byte key id plus the 32-byte nonce; a bare
        // nonce (the old version 2 body shape) is truncated.
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(KIND_CHALLENGE, AUTH_VERSION, &nonce(3)),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::Truncated)
        ));
        // An AuthHello without the 4-byte key id is truncated as well.
        let mut old_hello = Vec::new();
        old_hello.push(METHOD_PSK);
        old_hello.push(5);
        old_hello.extend_from_slice(b"alice");
        old_hello.extend_from_slice(&nonce(1));
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(KIND_HELLO, AUTH_VERSION, &old_hello),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::Truncated)
        ));
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(KIND_RESPONSE, AUTH_VERSION, &[0u8; 31]),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::Truncated)
        ));
        // Hello needs the method byte and the name-length byte.
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(KIND_HELLO, AUTH_VERSION, &[METHOD_PSK]),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::Truncated)
        ));
        // Password frames with missing fields are truncated.
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(KIND_PASSWORD_RESPONSE, AUTH_VERSION, &[]),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::Truncated)
        ));
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(
                    KIND_PASSWORD_ACCEPT,
                    AUTH_VERSION,
                    &[PASSWORD_ACCEPT_OK; 32]
                ),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::Truncated)
        ));
    }

    #[test]
    fn trailing_bytes_are_rejected() {
        let challenge = encode(&AuthFrame::Challenge {
            key_id: PskKeyId(1),
            server_nonce: nonce(5),
        });
        let mut extended = challenge.clone();
        extended.push(0xAA);
        assert!(matches!(
            decode_auth_frame(&extended, MAX_AUTH_FRAME_BYTES),
            Err(AuthError::TrailingBytes { extra: 1 })
        ));
        // Trailing bytes inside the payload (covered by the length prefix).
        let mut payload = 1u32.to_le_bytes().to_vec();
        payload.extend_from_slice(&nonce(5));
        payload.push(0xBB);
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(KIND_CHALLENGE, AUTH_VERSION, &payload),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::TrailingBytes { extra: 1 })
        ));
        // Trailing bytes inside a Hello payload after the key id.
        let mut hello_payload_bytes = hello_payload(METHOD_PSK, b"alice", &nonce(3));
        hello_payload_bytes.push(0xCC);
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(KIND_HELLO, AUTH_VERSION, &hello_payload_bytes),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::TrailingBytes { extra: 1 })
        ));
        let mut accept_payload = vec![0x55u8; 33];
        accept_payload[32] = 0x01;
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(KIND_ACCEPT, AUTH_VERSION, &accept_payload),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::TrailingBytes { extra: 1 })
        ));
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(KIND_REJECT, AUTH_VERSION, &[1, 0]),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::TrailingBytes { extra: 1 })
        ));
        // Trailing bytes after a PasswordAccept payload.
        let mut accept = vec![PASSWORD_ACCEPT_OK];
        accept.extend_from_slice(&nonce(4));
        accept.push(0xDD);
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(KIND_PASSWORD_ACCEPT, AUTH_VERSION, &accept),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::TrailingBytes { extra: 1 })
        ));
        // Bytes after the declared frame boundary are rejected even for a
        // PasswordResponse.
        let mut password_frame = encode(&AuthFrame::PasswordResponse {
            password: Zeroizing::new(b"long enough".to_vec()),
        });
        password_frame.push(0xEE);
        assert!(matches!(
            decode_auth_frame(&password_frame, MAX_AUTH_FRAME_BYTES),
            Err(AuthError::TrailingBytes { extra: 1 })
        ));
    }

    #[test]
    fn oversized_frames_are_rejected_before_reading_the_body() {
        // Declares 600 body bytes (602 total) with no body present at all.
        let mut declared = Vec::new();
        declared.extend_from_slice(&600u16.to_le_bytes());
        assert!(matches!(
            decode_auth_frame(&declared, MAX_AUTH_FRAME_BYTES),
            Err(AuthError::FrameTooLarge {
                len: 602,
                limit: 512
            })
        ));
        let mut cursor = io::Cursor::new(declared);
        assert!(matches!(
            read_auth_frame(&mut cursor, MAX_AUTH_FRAME_BYTES),
            Err(AuthError::FrameTooLarge {
                len: 602,
                limit: 512
            })
        ));

        // Exactly at the configured cap: a 64-byte name Hello is 106 bytes
        // (2 prefix + 2 kind/version + 1 method + 1 name_len + 64 + 32 + 4).
        let long_name = "a".repeat(MAX_USERNAME_LEN);
        let hello = encode(&AuthFrame::Hello {
            method: AuthMethod::Psk,
            name: long_name.clone(),
            client_nonce: nonce(2),
            key_id: PskKeyId::CURRENT,
        });
        assert_eq!(hello.len(), MIN_AUTH_FRAME_BYTES);
        assert_eq!(MIN_AUTH_FRAME_BYTES, 106);
        assert!(decode_auth_frame(&hello, MIN_AUTH_FRAME_BYTES).is_ok());
        assert!(matches!(
            decode_auth_frame(&hello, MIN_AUTH_FRAME_BYTES - 1),
            Err(AuthError::FrameTooLarge { len, limit })
                if len == MIN_AUTH_FRAME_BYTES && limit == MIN_AUTH_FRAME_BYTES - 1
        ));
        // A 65-byte name no longer fits the minimum cap.
        let too_long_name = "a".repeat(MAX_USERNAME_LEN + 1);
        let hello = encode(&AuthFrame::Hello {
            method: AuthMethod::Psk,
            name: too_long_name,
            client_nonce: nonce(2),
            key_id: PskKeyId::CURRENT,
        });
        assert_eq!(hello.len(), MIN_AUTH_FRAME_BYTES + 1);
        assert!(matches!(
            decode_auth_frame(&hello, MIN_AUTH_FRAME_BYTES),
            Err(AuthError::FrameTooLarge { len, limit })
                if len == MIN_AUTH_FRAME_BYTES + 1 && limit == MIN_AUTH_FRAME_BYTES
        ));
    }

    #[test]
    fn versions_kinds_and_fixed_fields_are_strict() {
        // Version 1 (the pre-method protocol), version 2 (the pre-key-id
        // protocol), and any other version are rejected for every frame kind.
        for kind in [
            KIND_HELLO,
            KIND_CHALLENGE,
            KIND_RESPONSE,
            KIND_ACCEPT,
            KIND_REJECT,
            KIND_PASSWORD_RESPONSE,
            KIND_PASSWORD_ACCEPT,
        ] {
            for old in [1u8, 2] {
                assert!(matches!(
                    decode_auth_frame(&raw_frame(kind, old, &nonce(1)), MAX_AUTH_FRAME_BYTES),
                    Err(AuthError::UnsupportedVersion { found }) if found == old
                ));
            }
        }
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(KIND_CHALLENGE, 4, &nonce(1)),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::UnsupportedVersion { found: 4 })
        ));
        assert!(matches!(
            decode_auth_frame(&raw_frame(99, AUTH_VERSION, &[]), MAX_AUTH_FRAME_BYTES),
            Err(AuthError::InvalidKind { kind: 99 })
        ));
        // Challenge with a zero nonce is rejected even with a valid key id.
        let mut zero_challenge = 1u32.to_le_bytes().to_vec();
        zero_challenge.extend_from_slice(&[0u8; 32]);
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(KIND_CHALLENGE, AUTH_VERSION, &zero_challenge),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::InvalidNonce)
        ));
        let mut zero_hello = hello_payload(METHOD_PSK, b"alice", &[0u8; 32]);
        zero_hello[1] = 5;
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(KIND_HELLO, AUTH_VERSION, &zero_hello),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::InvalidNonce)
        ));
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(KIND_REJECT, AUTH_VERSION, &[2]),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::MalformedFrame)
        ));
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(KIND_REJECT, AUTH_VERSION, &[]),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::Truncated)
        ));
        // A client/server frame with the wrong direction kind decodes fine but
        // is rejected by the state machine (see handshake tests below).
        assert!(decode_auth_frame(
            &raw_frame(
                KIND_HELLO,
                AUTH_VERSION,
                &hello_payload(METHOD_PSK, b"a", &nonce(4))
            ),
            MAX_AUTH_FRAME_BYTES
        )
        .is_ok());
    }

    #[test]
    fn hello_method_and_password_fields_are_strict() {
        // Unknown method bytes are rejected at decode time.
        for method in [0u8, 3, 200, 255] {
            assert!(
                matches!(
                    decode_auth_frame(
                        &raw_frame(
                            KIND_HELLO,
                            AUTH_VERSION,
                            &hello_payload(method, b"alice", &nonce(1))
                        ),
                        MAX_AUTH_FRAME_BYTES
                    ),
                    Err(AuthError::UnknownMethod { method: found }) if found == method
                ),
                "method {method} must be rejected"
            );
        }
        for (method, expected) in [
            (METHOD_PSK, AuthMethod::Psk),
            (METHOD_PASSWORD, AuthMethod::Password),
        ] {
            let frame = decode_auth_frame(
                &raw_frame(
                    KIND_HELLO,
                    AUTH_VERSION,
                    &hello_payload(method, b"alice", &nonce(1)),
                ),
                MAX_AUTH_FRAME_BYTES,
            )
            .expect("valid hello");
            assert!(matches!(
                frame,
                AuthFrame::Hello { method: decoded, .. } if decoded == expected
            ));
        }

        // PSK hellos may request any key id; the decoded value is preserved.
        let frame = decode_auth_frame(
            &raw_frame(
                KIND_HELLO,
                AUTH_VERSION,
                &hello_payload_with_key_id(METHOD_PSK, b"alice", &nonce(1), PskKeyId(9)),
            ),
            MAX_AUTH_FRAME_BYTES,
        )
        .expect("valid PSK hello with key id");
        assert!(matches!(
            frame,
            AuthFrame::Hello { method: AuthMethod::Psk, key_id, .. } if key_id == PskKeyId(9)
        ));
        // Password hellos must carry the reserved key id 0.
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(
                    KIND_HELLO,
                    AUTH_VERSION,
                    &hello_payload_with_key_id(METHOD_PASSWORD, b"alice", &nonce(1), PskKeyId(9))
                ),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::MalformedFrame)
        ));

        // PasswordResponse: empty / oversized / non-UTF-8 are rejected.
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(KIND_PASSWORD_RESPONSE, AUTH_VERSION, &[]),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::Truncated)
        ));
        let too_long = vec![b'a'; MAX_PASSWORD_BYTES + 1];
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(KIND_PASSWORD_RESPONSE, AUTH_VERSION, &too_long),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::InvalidPassword)
        ));
        let max_ok = vec![b'a'; MAX_PASSWORD_BYTES];
        assert!(decode_auth_frame(
            &raw_frame(KIND_PASSWORD_RESPONSE, AUTH_VERSION, &max_ok),
            MAX_AUTH_FRAME_BYTES
        )
        .is_ok());
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(KIND_PASSWORD_RESPONSE, AUTH_VERSION, &[0xFF, 0xFE]),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::InvalidPassword)
        ));
        // UTF-8 with spaces and multi-byte characters is accepted.
        let unicode = "p\u{e4}ss w\u{f6}rd".as_bytes();
        assert!(decode_auth_frame(
            &raw_frame(KIND_PASSWORD_RESPONSE, AUTH_VERSION, unicode),
            MAX_AUTH_FRAME_BYTES
        )
        .is_ok());

        // PasswordAccept: status must be 1 and the nonce non-zero.
        let mut payload = vec![2u8];
        payload.extend_from_slice(&nonce(3));
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(KIND_PASSWORD_ACCEPT, AUTH_VERSION, &payload),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::MalformedFrame)
        ));
        let mut payload = vec![PASSWORD_ACCEPT_OK];
        payload.extend_from_slice(&[0u8; 32]);
        assert!(matches!(
            decode_auth_frame(
                &raw_frame(KIND_PASSWORD_ACCEPT, AUTH_VERSION, &payload),
                MAX_AUTH_FRAME_BYTES
            ),
            Err(AuthError::InvalidNonce)
        ));
    }

    #[test]
    fn invalid_usernames_in_hello_are_rejected() {
        let bad: Vec<Vec<u8>> = vec![
            Vec::new(),
            b"bad name".to_vec(),
            b"bad\nname".to_vec(),
            b"tab\tname".to_vec(),
            b"nul\0name".to_vec(),
            "caf\u{e9}".as_bytes().to_vec(),
            b"\xff\xfe".to_vec(),
            vec![b'a'; MAX_USERNAME_LEN + 1],
        ];
        for name in bad {
            let payload = hello_payload(METHOD_PSK, &name, &nonce(1));
            let frame = raw_frame(KIND_HELLO, AUTH_VERSION, &payload);
            assert!(
                matches!(
                    decode_auth_frame(&frame, MAX_AUTH_FRAME_BYTES),
                    Err(AuthError::InvalidName)
                ),
                "name {name:?} must be rejected"
            );
        }
        let long = "a".repeat(MAX_USERNAME_LEN);
        for method in [METHOD_PSK, METHOD_PASSWORD] {
            let hello = encode(&AuthFrame::Hello {
                method: if method == METHOD_PSK {
                    AuthMethod::Psk
                } else {
                    AuthMethod::Password
                },
                name: long.clone(),
                client_nonce: nonce(1),
                key_id: PskKeyId::CURRENT,
            });
            assert!(decode_auth_frame(&hello, MAX_AUTH_FRAME_BYTES).is_ok());
        }
    }

    #[test]
    fn mac_context_is_exact_and_domain_separated() {
        let client_nonce = nonce(0x0A);
        let server_nonce = nonce(0x0B);
        let name = "alice";
        let key_id = PskKeyId(7);
        let mut expected_mac = HmacSha256::new_from_slice(&SECRET_A).unwrap();
        expected_mac.update(b"TRIT-AUTH-V3");
        expected_mac.update(&[METHOD_PSK]);
        expected_mac.update(&key_id.0.to_le_bytes());
        expected_mac.update(&(name.len() as u16).to_le_bytes());
        expected_mac.update(name.as_bytes());
        expected_mac.update(&client_nonce);
        expected_mac.update(&server_nonce);
        let expected_bytes = expected_mac.finalize().into_bytes();
        let mut expected = [0u8; 32];
        expected.copy_from_slice(&expected_bytes);
        assert_eq!(
            client_mac(
                &SECRET_A,
                AuthMethod::Psk,
                key_id,
                name,
                &client_nonce,
                &server_nonce
            )
            .unwrap(),
            expected
        );

        let mut expected_server = HmacSha256::new_from_slice(&SECRET_A).unwrap();
        expected_server.update(b"TRIT-AUTH-ACCEPT-V3");
        expected_server.update(&[METHOD_PSK]);
        expected_server.update(&key_id.0.to_le_bytes());
        expected_server.update(&(name.len() as u16).to_le_bytes());
        expected_server.update(name.as_bytes());
        expected_server.update(&client_nonce);
        expected_server.update(&server_nonce);
        let expected_server_bytes = expected_server.finalize().into_bytes();
        let mut expected_server = [0u8; 32];
        expected_server.copy_from_slice(&expected_server_bytes);
        assert_eq!(
            server_mac(
                &SECRET_A,
                AuthMethod::Psk,
                key_id,
                name,
                &client_nonce,
                &server_nonce
            )
            .unwrap(),
            expected_server
        );

        assert_ne!(expected, expected_server);
        assert_eq!(CLIENT_MAC_DOMAIN, b"TRIT-AUTH-V3");
        assert_eq!(SERVER_MAC_DOMAIN, b"TRIT-AUTH-ACCEPT-V3");

        // Every bound field changes the MAC: key id, method, name, and nonces.
        for (other_key, other_method, other_name) in [
            (PskKeyId(8), AuthMethod::Psk, "alice"),
            (PskKeyId(0), AuthMethod::Psk, "alice"),
            (key_id, AuthMethod::Password, "alice"),
            (key_id, AuthMethod::Psk, "alica"),
        ] {
            let other = client_mac(
                &SECRET_A,
                other_method,
                other_key,
                other_name,
                &client_nonce,
                &server_nonce,
            )
            .unwrap();
            assert_ne!(other, expected);
        }
        assert_ne!(
            client_mac(
                &SECRET_A,
                AuthMethod::Psk,
                key_id,
                name,
                &nonce(0x0C),
                &server_nonce
            )
            .unwrap(),
            expected
        );
    }

    #[test]
    fn mac_verification_accepts_only_the_exact_tag() {
        let client_nonce = nonce(0x31);
        let server_nonce = nonce(0x32);
        let key_id = PskKeyId(3);
        let tag = client_mac(
            &SECRET_A,
            AuthMethod::Psk,
            key_id,
            "alice",
            &client_nonce,
            &server_nonce,
        )
        .unwrap();
        assert!(verify_client_mac(
            &SECRET_A,
            AuthMethod::Psk,
            key_id,
            "alice",
            &client_nonce,
            &server_nonce,
            &tag
        )
        .unwrap());
        assert!(!verify_client_mac(
            &SECRET_B,
            AuthMethod::Psk,
            key_id,
            "alice",
            &client_nonce,
            &server_nonce,
            &tag
        )
        .unwrap());
        // A different key id or method cannot verify the same tag.
        assert!(!verify_client_mac(
            &SECRET_A,
            AuthMethod::Psk,
            PskKeyId(4),
            "alice",
            &client_nonce,
            &server_nonce,
            &tag
        )
        .unwrap());
        assert!(!verify_client_mac(
            &SECRET_A,
            AuthMethod::Password,
            key_id,
            "alice",
            &client_nonce,
            &server_nonce,
            &tag
        )
        .unwrap());
        let mut flipped = tag;
        flipped[31] ^= 0x01;
        assert!(!verify_client_mac(
            &SECRET_A,
            AuthMethod::Psk,
            key_id,
            "alice",
            &client_nonce,
            &server_nonce,
            &flipped
        )
        .unwrap());
        assert!(!verify_client_mac(
            &SECRET_A,
            AuthMethod::Psk,
            key_id,
            "alica",
            &client_nonce,
            &server_nonce,
            &tag
        )
        .unwrap());
        assert!(!verify_client_mac(
            &SECRET_A,
            AuthMethod::Psk,
            key_id,
            "alice",
            &nonce(0x33),
            &server_nonce,
            &tag
        )
        .unwrap());
        assert!(!verify_client_mac(
            &SECRET_A,
            AuthMethod::Psk,
            key_id,
            "alice",
            &client_nonce,
            &nonce(0x33),
            &tag
        )
        .unwrap());

        let server_tag = server_mac(
            &SECRET_A,
            AuthMethod::Psk,
            key_id,
            "alice",
            &client_nonce,
            &server_nonce,
        )
        .unwrap();
        assert!(verify_server_mac(
            &SECRET_A,
            AuthMethod::Psk,
            key_id,
            "alice",
            &client_nonce,
            &server_nonce,
            &server_tag
        )
        .unwrap());
        assert!(!verify_server_mac(
            &SECRET_A,
            AuthMethod::Psk,
            key_id,
            "alice",
            &client_nonce,
            &server_nonce,
            &tag
        )
        .unwrap());
        assert!(!verify_server_mac(
            &SECRET_A,
            AuthMethod::Psk,
            PskKeyId(4),
            "alice",
            &client_nonce,
            &server_nonce,
            &server_tag
        )
        .unwrap());
        let mut bad_server = server_tag;
        bad_server[0] ^= 0x80;
        assert!(!verify_server_mac(
            &SECRET_A,
            AuthMethod::Psk,
            key_id,
            "alice",
            &client_nonce,
            &server_nonce,
            &bad_server
        )
        .unwrap());
        assert!(!verify_server_mac(
            &SECRET_B,
            AuthMethod::Psk,
            key_id,
            "alice",
            &client_nonce,
            &server_nonce,
            &server_tag
        )
        .unwrap());
    }

    #[test]
    fn username_validation_boundaries() {
        assert!(validate_username("a").is_ok());
        assert!(validate_username("A").is_ok());
        assert!(validate_username("0").is_ok());
        assert!(validate_username("aZ09_.-").is_ok());
        assert!(validate_username(&"x".repeat(64)).is_ok());
        for bad in [
            "",
            " ",
            "a b",
            "a/b",
            "a@b",
            "a:b",
            "caf\u{e9}",
            "\u{7f}",
            "\u{1}",
            "\n",
            "x".repeat(65).as_str(),
        ] {
            assert!(
                matches!(validate_username(bad), Err(SecureError::InvalidUsername)),
                "{bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn auth_store_bounds_duplicates_and_removals() {
        let mut store = AuthStore::new();
        assert!(store.is_empty());
        assert_eq!(store.len(), 0);
        assert_eq!(store.capacity(), DEFAULT_MAX_USERS);
        assert_eq!(store.max_keys_per_user(), MAX_PSK_KEYS_PER_USER);
        assert_eq!(MAX_PSK_KEYS_PER_USER, 4);
        store.insert("alice", SECRET_A).unwrap();
        assert_eq!(store.len(), 1);
        assert!(!store.is_empty());
        // Initial key gets id 1 and is current.
        assert_eq!(
            store.resolve_key("alice", PskKeyId::CURRENT),
            Some((PskKeyId(1), &SECRET_A))
        );
        assert_eq!(
            store.psk_keys("alice"),
            vec![PskKeyInfo {
                id: PskKeyId(1),
                current: true
            }]
        );
        assert!(matches!(
            store.insert("alice", SECRET_B),
            Err(SecureError::DuplicateUser)
        ));
        // Duplicate insert must not replace the stored secret.
        assert_eq!(
            store.resolve_key("alice", PskKeyId::CURRENT),
            Some((PskKeyId(1), &SECRET_A))
        );
        store.insert("bob", SECRET_B).unwrap();
        assert_eq!(store.len(), 2);
        assert_eq!(
            store.resolve_key("bob", PskKeyId::CURRENT),
            Some((PskKeyId(2), &SECRET_B))
        );
    }

    #[test]
    fn auth_store_psk_rotation_grace_retire_and_limits() {
        let mut store = AuthStore::with_capacity_and_max_keys(4, 3);
        assert_eq!(store.max_keys_per_user(), 3);
        assert!(matches!(
            store.rotate_psk("alice", SECRET_B),
            Err(SecureError::UnknownUser)
        ));
        assert!(matches!(
            store.rotate_psk("bad name", SECRET_B),
            Err(SecureError::InvalidUsername)
        ));
        assert!(store.psk_keys("alice").is_empty());

        store.insert("alice", SECRET_A).unwrap();
        let id1 = PskKeyId(1);
        // rotate adds a new key id > old id and makes it current; old stays.
        let id2 = store.rotate_psk("alice", SECRET_B).unwrap();
        assert!(id2 > id1);
        assert_eq!(id2, PskKeyId(2));
        assert_eq!(
            store.psk_keys("alice"),
            vec![
                PskKeyInfo {
                    id: id1,
                    current: false
                },
                PskKeyInfo {
                    id: id2,
                    current: true
                }
            ]
        );
        // Key 0 selects current; explicit ids select exact keys.
        assert_eq!(
            store.resolve_key("alice", PskKeyId::CURRENT),
            Some((id2, &SECRET_B))
        );
        assert_eq!(store.resolve_key("alice", id1), Some((id1, &SECRET_A)));
        assert_eq!(store.resolve_key("alice", id2), Some((id2, &SECRET_B)));
        assert_eq!(store.resolve_key("alice", PskKeyId(99)), None);
        assert_eq!(store.resolve_key("mallory", PskKeyId::CURRENT), None);

        // Retire the previous key.
        assert!(matches!(store.retire_psk("alice", id1), Ok(true)));
        assert!(matches!(store.retire_psk("alice", id1), Ok(false)));
        assert!(matches!(store.retire_psk("mallory", id1), Ok(false)));
        assert_eq!(store.resolve_key("alice", id1), None);
        // Removing the current key or the reserved id 0 is an explicit error.
        assert!(matches!(
            store.retire_psk("alice", id2),
            Err(SecureError::CannotRetireCurrentPskKey)
        ));
        assert!(matches!(
            store.retire_psk("alice", PskKeyId::CURRENT),
            Err(SecureError::CannotRetireCurrentPskKey)
        ));
        assert_eq!(
            store.resolve_key("alice", PskKeyId::CURRENT),
            Some((id2, &SECRET_B))
        );

        // Fill to the per-user limit; the next rotation fails explicitly and
        // leaves every existing key (and the current key) untouched.
        let id3 = store.rotate_psk("alice", [0x33; AUTH_SECRET_LEN]).unwrap();
        assert_eq!(id3, PskKeyId(3));
        let id4 = store.rotate_psk("alice", [0x44; AUTH_SECRET_LEN]).unwrap();
        assert_eq!(id4, PskKeyId(4));
        assert!(matches!(
            store.rotate_psk("alice", [0x66; AUTH_SECRET_LEN]),
            Err(SecureError::PskKeyLimitExceeded { limit: 3 })
        ));
        assert_eq!(
            store.psk_keys("alice"),
            vec![
                PskKeyInfo {
                    id: id2,
                    current: false
                },
                PskKeyInfo {
                    id: id3,
                    current: false
                },
                PskKeyInfo {
                    id: id4,
                    current: true
                },
            ]
        );
        assert_eq!(store.resolve_key("alice", id2), Some((id2, &SECRET_B)));
        assert_eq!(
            store.resolve_key("alice", id3),
            Some((id3, &[0x33; AUTH_SECRET_LEN]))
        );
        assert_eq!(
            store.resolve_key("alice", PskKeyId::CURRENT),
            Some((id4, &[0x44; AUTH_SECRET_LEN]))
        );
        // Retiring a previous key frees room for another rotation.
        assert!(matches!(store.retire_psk("alice", id2), Ok(true)));
        let id5 = store.rotate_psk("alice", [0x55; AUTH_SECRET_LEN]).unwrap();
        assert!(id5 > id4);
        assert_eq!(
            store.resolve_key("alice", PskKeyId::CURRENT),
            Some((id5, &[0x55; AUTH_SECRET_LEN]))
        );

        // Removing the user removes every key; key ids are never reused.
        assert!(store.remove("alice"));
        assert!(store.psk_keys("alice").is_empty());
        assert_eq!(store.resolve_key("alice", PskKeyId::CURRENT), None);
        assert_eq!(store.resolve_key("alice", id5), None);
        assert!(matches!(
            store.rotate_psk("alice", SECRET_A),
            Err(SecureError::UnknownUser)
        ));
        store.insert("alice", SECRET_A).unwrap();
        let fresh = store.psk_keys("alice");
        assert_eq!(fresh.len(), 1);
        assert!(fresh[0].current);
        assert!(fresh[0].id > id5, "key ids must never be reused");
        // The old key id is not resurrected by the fresh insert.
        assert_eq!(store.resolve_key("alice", id5), None);
        assert_eq!(
            store.resolve_key("alice", PskKeyId::CURRENT),
            Some((fresh[0].id, &SECRET_A))
        );

        // A zero per-user limit is clamped to one (a user always has a current
        // key) and rotation beyond it fails explicitly.
        let mut single = AuthStore::with_capacity_and_max_keys(1, 0);
        assert_eq!(single.max_keys_per_user(), 1);
        single.insert("bob", SECRET_B).unwrap();
        assert!(matches!(
            single.rotate_psk("bob", SECRET_A),
            Err(SecureError::PskKeyLimitExceeded { limit: 1 })
        ));
        assert_eq!(single.psk_keys("bob").len(), 1);
    }

    #[test]
    fn auth_store_key_id_overflow_is_explicit() {
        // Force the store-wide counter to the last allocatable value; the
        // next allocation must fail explicitly instead of wrapping to 0/reuse.
        let mut store = AuthStore::new();
        store.insert("alice", SECRET_A).unwrap();
        store.next_id = u32::MAX;
        assert!(matches!(
            store.rotate_psk("alice", SECRET_B),
            Err(SecureError::PskKeyIdExhausted)
        ));
        // Failed rotation left the keys unchanged, and a fresh user insertion
        // also reports exhaustion without mutating the store.
        assert_eq!(store.psk_keys("alice").len(), 1);
        assert!(matches!(
            store.insert("bob", SECRET_B),
            Err(SecureError::PskKeyIdExhausted)
        ));
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn auth_store_capacity_and_removal() {
        let mut store = AuthStore::with_capacity(2);
        store.insert("alice", SECRET_A).unwrap();
        store.insert("bob", SECRET_B).unwrap();
        assert!(matches!(
            store.insert("carol", SECRET_A),
            Err(SecureError::AuthStoreFull { limit: 2 })
        ));
        // A duplicate at capacity is still reported as a duplicate.
        assert!(matches!(
            store.insert("bob", SECRET_A),
            Err(SecureError::DuplicateUser)
        ));
        assert!(store.remove("alice"));
        assert!(!store.remove("alice"));
        assert_eq!(store.len(), 1);
        store.insert("carol", SECRET_A).unwrap();
        assert_eq!(store.len(), 2);
        assert!(matches!(
            store.insert("bad name", SECRET_A),
            Err(SecureError::InvalidUsername)
        ));
        let mut zero = AuthStore::with_capacity(0);
        assert!(matches!(
            zero.insert("alice", SECRET_A),
            Err(SecureError::AuthStoreFull { limit: 0 })
        ));
        assert_eq!(AuthStore::default().capacity(), DEFAULT_MAX_USERS);
    }

    #[test]
    fn debug_output_redacts_secrets() {
        let creds = AuthCredentials::new("alice", [0xAB; AUTH_SECRET_LEN]).unwrap();
        assert_eq!(creds.username(), "alice");
        let text = format!("{creds:?}");
        assert!(text.contains("alice"));
        assert!(text.contains("<redacted>"));
        assert!(!text.contains("abab"));
        assert!(!text.contains("171"));

        let mut store = AuthStore::new();
        store.insert("alice", [0xAB; AUTH_SECRET_LEN]).unwrap();
        let text = format!("{store:?}");
        assert!(!text.contains("abab"));
        assert!(!text.contains("171"));
        assert!(!text.contains("alice"));
    }

    #[test]
    fn credentials_validate_username() {
        let default = AuthCredentials::new("alice", SECRET_A).unwrap();
        assert_eq!(default.key_id(), PskKeyId::CURRENT);
        assert_eq!(default.key_id(), PskKeyId(0));
        let pinned = AuthCredentials::new_with_key_id("alice", SECRET_A, PskKeyId(7)).unwrap();
        assert_eq!(pinned.key_id(), PskKeyId(7));
        assert!(PskKeyId(7) > PskKeyId(6));
        assert_eq!(format!("{}", PskKeyId(7)), "7");
        let debug = format!("{pinned:?}");
        assert!(debug.contains("key_id: PskKeyId(7)"));
        assert!(!debug.contains("a1a1"));
        for bad in [
            "",
            "bad name",
            "bad\nname",
            "caf\u{e9}",
            "x".repeat(65).as_str(),
        ] {
            assert!(matches!(
                AuthCredentials::new(bad, SECRET_A),
                Err(SecureError::InvalidUsername)
            ));
            assert!(matches!(
                AuthCredentials::new_with_key_id(bad, SECRET_A, PskKeyId(3)),
                Err(SecureError::InvalidUsername)
            ));
        }
    }

    #[test]
    fn server_auth_configuration_selects_methods() {
        let psk_only = psk_auth(&[("alice", SECRET_A)]);
        assert!(psk_only.allows(AuthMethod::Psk));
        assert!(!psk_only.allows(AuthMethod::Password));
        assert!(psk_only.psk_store().is_some());
        assert!(psk_only.password_store().is_none());

        let password_only = password_auth(&[("alice", "correct horse")]);
        assert!(!password_only.allows(AuthMethod::Psk));
        assert!(password_only.allows(AuthMethod::Password));
        assert!(password_only.psk_store().is_none());
        assert!(password_only.password_store().is_some());

        let both = ServerAuth::psk_or_password(
            AuthStore::new(),
            PasswordStore::with_policy(test_password_policy()).unwrap(),
        );
        assert!(both.allows(AuthMethod::Psk));
        assert!(both.allows(AuthMethod::Password));
        assert!(both.psk_store().is_some());
        assert!(both.password_store().is_some());

        let from_psk: ServerAuth = AuthStore::new().into();
        assert!(from_psk.allows(AuthMethod::Psk));
        let from_password: ServerAuth = PasswordStore::with_policy(test_password_policy())
            .unwrap()
            .into();
        assert!(from_password.allows(AuthMethod::Password));

        // Debug of the server auth configuration never leaks stored data.
        let mut store = AuthStore::new();
        store.insert("alice", [0xAB; AUTH_SECRET_LEN]).unwrap();
        let text = format!("{:?}", ServerAuth::psk(store));
        assert!(text.contains("AuthStore"));
        assert!(!text.contains("alice"));
        assert!(!text.contains("abab"));
    }

    #[test]
    fn client_sends_hello_and_response_for_a_challenge() {
        let creds = AuthCredentials::new("alice", SECRET_A).unwrap();
        let challenge_nonce = nonce(0x77);
        let resolved_id = PskKeyId(5);
        let mut input = encode(&AuthFrame::Challenge {
            key_id: resolved_id,
            server_nonce: challenge_nonce,
        });
        // No Accept follows, so the client must fail with UnexpectedEof after
        // it has already sent its proof.
        let mut stream = MockStream::new(input.clone());
        let err = authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES).unwrap_err();
        assert!(matches!(err, SecureError::Auth(AuthError::UnexpectedEof)));
        let frames = stream.frames();
        assert_eq!(frames.len(), 2);
        let client_nonce = match &frames[0] {
            AuthFrame::Hello {
                method,
                name,
                client_nonce,
                key_id,
            } => {
                assert_eq!(*method, AuthMethod::Psk);
                assert_eq!(name, "alice");
                assert!(!is_zero_nonce(client_nonce));
                // Requests the current key (0) by default.
                assert_eq!(*key_id, PskKeyId::CURRENT);
                *client_nonce
            }
            other => panic!("expected Hello, got {other:?}"),
        };
        // A request of 0 accepts the server's non-zero resolved id and binds
        // that id into the MAC.
        let expected = client_mac(
            &SECRET_A,
            AuthMethod::Psk,
            resolved_id,
            "alice",
            &client_nonce,
            &challenge_nonce,
        )
        .unwrap();
        assert_eq!(frames[1], AuthFrame::Response { mac: expected });

        // With an AuthReject after the challenge the client returns AuthFailed.
        input.extend_from_slice(&encode(&AuthFrame::Reject));
        let mut stream = MockStream::new(input);
        let err = authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES).unwrap_err();
        assert!(matches!(err, SecureError::AuthFailed));

        // A server echoing key id 0 for a current-key request is rejected.
        let bad_zero = encode(&AuthFrame::Challenge {
            key_id: PskKeyId::CURRENT,
            server_nonce: challenge_nonce,
        });
        let mut stream = MockStream::new(bad_zero);
        assert!(matches!(
            authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
            Err(SecureError::AuthFailed)
        ));

        // An explicit key id request requires an exact echo.
        let pinned = AuthCredentials::new_with_key_id("alice", SECRET_A, PskKeyId(9)).unwrap();
        let challenge = encode(&AuthFrame::Challenge {
            key_id: PskKeyId(9),
            server_nonce: challenge_nonce,
        });
        let mut stream = MockStream::new(challenge);
        let err = authenticate_client_psk(&mut stream, &pinned, MAX_AUTH_FRAME_BYTES).unwrap_err();
        assert!(matches!(err, SecureError::Auth(AuthError::UnexpectedEof)));
        let frames = stream.frames();
        assert_eq!(frames.len(), 2);
        let client_nonce = match &frames[0] {
            AuthFrame::Hello { key_id, .. } => {
                assert_eq!(*key_id, PskKeyId(9));
                *key_id
            }
            other => panic!("expected Hello, got {other:?}"),
        };
        let _ = client_nonce;
        let expected = client_mac(
            &SECRET_A,
            AuthMethod::Psk,
            PskKeyId(9),
            "alice",
            match &frames[0] {
                AuthFrame::Hello { client_nonce, .. } => client_nonce,
                _ => unreachable!(),
            },
            &challenge_nonce,
        )
        .unwrap();
        assert_eq!(frames[1], AuthFrame::Response { mac: expected });

        // Echoing a different key id than requested fails before any response.
        let mismatch = encode(&AuthFrame::Challenge {
            key_id: PskKeyId(10),
            server_nonce: challenge_nonce,
        });
        let mut stream = MockStream::new(mismatch);
        assert!(matches!(
            authenticate_client_psk(&mut stream, &pinned, MAX_AUTH_FRAME_BYTES),
            Err(SecureError::AuthFailed)
        ));
        assert_eq!(stream.frames().len(), 1);
    }

    #[test]
    fn psk_client_rejects_bad_or_missing_server_confirmation() {
        let creds = AuthCredentials::new("alice", SECRET_A).unwrap();
        let challenge = encode(&AuthFrame::Challenge {
            key_id: PskKeyId(1),
            server_nonce: nonce(0x55),
        });
        // Wrong server MAC: the Accept tag cannot be verified.
        for bad_tag in [[0u8; 32], [0xAA; 32]] {
            let mut input = challenge.clone();
            input.extend_from_slice(&encode(&AuthFrame::Accept {
                server_mac: bad_tag,
            }));
            let mut stream = MockStream::new(input);
            let err =
                authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES).unwrap_err();
            assert!(matches!(err, SecureError::AuthFailed));
        }
    }

    #[test]
    fn client_rejects_unexpected_frames_and_handshake_eof() {
        let creds = AuthCredentials::new("alice", SECRET_A).unwrap();
        // EOF before Challenge.
        let mut stream = MockStream::new(Vec::new());
        assert!(matches!(
            authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
            Err(SecureError::Auth(AuthError::UnexpectedEof))
        ));
        // Reject instead of Challenge (for example a method mismatch) maps to
        // the generic AuthFailed.
        let mut stream = MockStream::new(encode(&AuthFrame::Reject));
        assert!(matches!(
            authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
            Err(SecureError::AuthFailed)
        ));
        // An Accept where a Challenge belongs.
        let mut stream = MockStream::new(encode(&AuthFrame::Accept {
            server_mac: [1u8; 32],
        }));
        assert!(matches!(
            authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
            Err(SecureError::Auth(AuthError::UnexpectedFrame {
                expected: "Challenge",
                found: "Accept"
            }))
        ));
        // A PasswordAccept where a Challenge belongs.
        let mut stream = MockStream::new(encode(&AuthFrame::PasswordAccept {
            server_nonce: nonce(1),
        }));
        assert!(matches!(
            authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
            Err(SecureError::Auth(AuthError::UnexpectedFrame {
                expected: "Challenge",
                found: "PasswordAccept"
            }))
        ));
        // A second AuthHello where a Challenge belongs.
        let mut stream = MockStream::new(encode(&AuthFrame::Hello {
            method: AuthMethod::Psk,
            name: "alice".to_owned(),
            client_nonce: nonce(1),
            key_id: PskKeyId::CURRENT,
        }));
        assert!(matches!(
            authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
            Err(SecureError::Auth(AuthError::UnexpectedFrame {
                expected: "Challenge",
                found: "AuthHello"
            }))
        ));
        // A valid Challenge followed by a Response (wrong direction).
        let mut input = encode(&AuthFrame::Challenge {
            key_id: PskKeyId(1),
            server_nonce: nonce(0x12),
        });
        input.extend_from_slice(&encode(&AuthFrame::Response { mac: [2u8; 32] }));
        let mut stream = MockStream::new(input);
        assert!(matches!(
            authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
            Err(SecureError::Auth(AuthError::UnexpectedFrame {
                expected: "Accept or AuthReject",
                found: "Response"
            }))
        ));
        // A PasswordAccept after the PSK proof is not accepted as confirmation.
        let mut input = encode(&AuthFrame::Challenge {
            key_id: PskKeyId(1),
            server_nonce: nonce(0x13),
        });
        input.extend_from_slice(&encode(&AuthFrame::PasswordAccept {
            server_nonce: nonce(0x13),
        }));
        let mut stream = MockStream::new(input);
        assert!(matches!(
            authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
            Err(SecureError::Auth(AuthError::UnexpectedFrame {
                expected: "Accept or AuthReject",
                found: "PasswordAccept"
            }))
        ));

        // Old version 2 frames (no key id) are rejected with UnsupportedVersion.
        let v2_challenge = raw_frame(KIND_CHALLENGE, 2, &nonce(0x14));
        let mut stream = MockStream::new(v2_challenge);
        assert!(matches!(
            authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
            Err(SecureError::Auth(AuthError::UnsupportedVersion {
                found: 2
            }))
        ));
    }

    #[test]
    fn password_client_sends_password_only_after_challenge_and_checks_echo() {
        let creds = PasswordCredentials::new("alice", "correct horse battery").unwrap();
        let challenge_nonce = nonce(0x66);
        let mut input = encode(&AuthFrame::Challenge {
            key_id: PskKeyId::CURRENT,
            server_nonce: challenge_nonce,
        });
        input.extend_from_slice(&encode(&AuthFrame::PasswordAccept {
            server_nonce: challenge_nonce,
        }));
        let mut stream = MockStream::new(input);
        let name = authenticate_client_password(&mut stream, &creds, MAX_AUTH_FRAME_BYTES).unwrap();
        assert_eq!(name, "alice");
        let frames = stream.frames();
        assert_eq!(frames.len(), 2);
        match &frames[0] {
            AuthFrame::Hello {
                method,
                name,
                client_nonce,
                key_id,
            } => {
                assert_eq!(*method, AuthMethod::Password);
                assert_eq!(name, "alice");
                assert!(!is_zero_nonce(client_nonce));
                assert_eq!(*key_id, PskKeyId::CURRENT);
            }
            other => panic!("expected Hello, got {other:?}"),
        }
        assert_eq!(
            frames[1],
            AuthFrame::PasswordResponse {
                password: Zeroizing::new(b"correct horse battery".to_vec())
            }
        );

        // Before receiving a Challenge the client sends only Hello: nothing
        // is written if the stream ends before the Challenge.
        let mut stream = MockStream::new(Vec::new());
        let err =
            authenticate_client_password(&mut stream, &creds, MAX_AUTH_FRAME_BYTES).unwrap_err();
        assert!(matches!(err, SecureError::Auth(AuthError::UnexpectedEof)));
        let frames = stream.frames();
        assert_eq!(frames.len(), 1);
        assert!(matches!(
            &frames[0],
            AuthFrame::Hello {
                method: AuthMethod::Password,
                ..
            }
        ));

        // Accept echoing a different nonce is rejected.
        let mut input = encode(&AuthFrame::Challenge {
            key_id: PskKeyId::CURRENT,
            server_nonce: challenge_nonce,
        });
        input.extend_from_slice(&encode(&AuthFrame::PasswordAccept {
            server_nonce: nonce(0x67),
        }));
        let mut stream = MockStream::new(input);
        assert!(matches!(
            authenticate_client_password(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
            Err(SecureError::AuthFailed)
        ));

        // A password Challenge echoing a non-zero key id is a protocol error.
        let mut stream = MockStream::new(encode(&AuthFrame::Challenge {
            key_id: PskKeyId(4),
            server_nonce: challenge_nonce,
        }));
        assert!(matches!(
            authenticate_client_password(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
            Err(SecureError::Auth(AuthError::MalformedFrame))
        ));

        // Reject instead of Challenge or after the password maps to AuthFailed.
        let mut stream = MockStream::new(encode(&AuthFrame::Reject));
        assert!(matches!(
            authenticate_client_password(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
            Err(SecureError::AuthFailed)
        ));
        let mut input = encode(&AuthFrame::Challenge {
            key_id: PskKeyId::CURRENT,
            server_nonce: challenge_nonce,
        });
        input.extend_from_slice(&encode(&AuthFrame::Reject));
        let mut stream = MockStream::new(input);
        assert!(matches!(
            authenticate_client_password(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
            Err(SecureError::AuthFailed)
        ));

        // A PSK Accept is not accepted as a password confirmation.
        let mut input = encode(&AuthFrame::Challenge {
            key_id: PskKeyId::CURRENT,
            server_nonce: challenge_nonce,
        });
        input.extend_from_slice(&encode(&AuthFrame::Accept {
            server_mac: [0x11; 32],
        }));
        let mut stream = MockStream::new(input);
        assert!(matches!(
            authenticate_client_password(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
            Err(SecureError::Auth(AuthError::UnexpectedFrame {
                expected: "PasswordAccept or AuthReject",
                found: "Accept"
            }))
        ));

        // A wrong frame where a Challenge belongs is a protocol error.
        let mut stream = MockStream::new(encode(&AuthFrame::Accept {
            server_mac: [0x22; 32],
        }));
        assert!(matches!(
            authenticate_client_password(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
            Err(SecureError::Auth(AuthError::UnexpectedFrame {
                expected: "Challenge",
                found: "Accept"
            }))
        ));
    }

    #[test]
    fn server_rejects_non_hello_first_frames_and_eof() {
        let auth = psk_auth(&[("alice", SECRET_A)]);
        let limiter = test_limiter();

        let mut stream = MockStream::new(Vec::new());
        assert!(matches!(
            run_server(&mut stream, &auth, &limiter),
            Err(SecureError::Auth(AuthError::UnexpectedEof))
        ));

        // A client proof as the first frame is the wrong direction.
        let mut stream = MockStream::new(encode(&AuthFrame::Response { mac: [3u8; 32] }));
        assert!(matches!(
            run_server(&mut stream, &auth, &limiter),
            Err(SecureError::Auth(AuthError::UnexpectedFrame {
                expected: "AuthHello",
                found: "Response"
            }))
        ));
        assert!(stream.frames().is_empty());

        // EOF after the Challenge: the server has already sent it.
        let hello = encode(&AuthFrame::Hello {
            method: AuthMethod::Psk,
            name: "alice".to_owned(),
            client_nonce: nonce(0x21),
            key_id: PskKeyId::CURRENT,
        });
        let mut stream = MockStream::new(hello);
        assert!(matches!(
            run_server(&mut stream, &auth, &limiter),
            Err(SecureError::Auth(AuthError::UnexpectedEof))
        ));
        let frames = stream.frames();
        assert_eq!(frames.len(), 1);
        assert!(
            matches!(&frames[0], AuthFrame::Challenge { key_id, server_nonce } if key_id == &PskKeyId(1) && !is_zero_nonce(server_nonce))
        );
    }

    #[test]
    fn server_sends_challenge_then_generic_reject_for_unknown_user_and_bad_mac() {
        let auth = psk_auth(&[("alice", SECRET_A)]);
        let limiter = test_limiter();

        let mut outputs = Vec::new();
        for name in ["alice", "mallory"] {
            let hello = encode(&AuthFrame::Hello {
                method: AuthMethod::Psk,
                name: name.to_owned(),
                client_nonce: nonce(0x42),
                key_id: PskKeyId::CURRENT,
            });
            let mut input = hello;
            input.extend_from_slice(&encode(&AuthFrame::Response { mac: [0x99; 32] }));
            let mut stream = MockStream::new(input);
            let err = run_server(&mut stream, &auth, &limiter).unwrap_err();
            assert!(matches!(err, SecureError::AuthFailed), "user {name}");
            let frames = stream.frames();
            assert_eq!(frames.len(), 2, "user {name}");
            let (resolved_id, server_nonce) = match &frames[0] {
                AuthFrame::Challenge {
                    key_id,
                    server_nonce,
                } => {
                    assert!(!is_zero_nonce(server_nonce));
                    (*key_id, *server_nonce)
                }
                other => panic!("expected Challenge, got {other:?}"),
            };
            // Both the real current key and the unknown user resolve to the
            // same plausible id (no user enumeration through the echo).
            assert_eq!(resolved_id, PskKeyId(1));
            // The response cannot be valid for this fresh challenge.
            let forged = client_mac(
                &SECRET_A,
                AuthMethod::Psk,
                resolved_id,
                name,
                &nonce(0x42),
                &server_nonce,
            )
            .unwrap();
            assert!(forged != [0x99; 32]);
            assert_eq!(frames[1], AuthFrame::Reject);
            outputs.push((frames[0].clone(), frames[1].clone()));
        }
        // Both failures use the same frame kinds (Challenge then a fixed
        // generic AuthReject); only the fresh nonce differs.
        assert!(matches!(outputs[0].1, AuthFrame::Reject));
        assert!(matches!(outputs[1].1, AuthFrame::Reject));

        // A wrong frame kind after the Challenge is rejected explicitly.
        let mut input = encode(&AuthFrame::Hello {
            method: AuthMethod::Psk,
            name: "alice".to_owned(),
            client_nonce: nonce(0x43),
            key_id: PskKeyId::CURRENT,
        });
        input.extend_from_slice(&encode(&AuthFrame::Accept {
            server_mac: [0x77; 32],
        }));
        let mut stream = MockStream::new(input);
        assert!(matches!(
            run_server(&mut stream, &auth, &limiter),
            Err(SecureError::Auth(AuthError::UnexpectedFrame {
                expected: "Response",
                found: "Accept"
            }))
        ));

        // A PasswordResponse where the PSK proof belongs is rejected too.
        let mut input = encode(&AuthFrame::Hello {
            method: AuthMethod::Psk,
            name: "alice".to_owned(),
            client_nonce: nonce(0x44),
            key_id: PskKeyId::CURRENT,
        });
        input.extend_from_slice(&encode(&AuthFrame::PasswordResponse {
            password: Zeroizing::new(b"correct horse".to_vec()),
        }));
        let mut stream = MockStream::new(input);
        assert!(matches!(
            run_server(&mut stream, &auth, &limiter),
            Err(SecureError::Auth(AuthError::UnexpectedFrame {
                expected: "Response",
                found: "PasswordResponse"
            }))
        ));
    }

    #[test]
    fn server_challenge_echoes_resolved_key_id_and_rejects_uniformly() {
        let mut store = AuthStore::new();
        store.insert("alice", SECRET_A).unwrap();
        let old_id = PskKeyId(1);
        let new_id = store.rotate_psk("alice", SECRET_B).unwrap();
        assert!(new_id > old_id);
        let auth = ServerAuth::psk(store);
        let limiter = test_limiter_high();

        // (requested key id, expected echoed resolved key id)
        let cases = [
            (PskKeyId::CURRENT, new_id),
            (old_id, old_id),
            (new_id, new_id),
            (PskKeyId(99), PskKeyId(99)),
        ];
        for (requested, expected_echo) in cases {
            let mut input = encode(&AuthFrame::Hello {
                method: AuthMethod::Psk,
                name: "alice".to_owned(),
                client_nonce: nonce(0x21),
                key_id: requested,
            });
            input.extend_from_slice(&encode(&AuthFrame::Response { mac: [0xAB; 32] }));
            let mut stream = MockStream::new(input);
            let err = run_server_with(&mut stream, &auth, &limiter).unwrap_err();
            assert!(
                matches!(err, SecureError::AuthFailed),
                "requested {requested}: {err:?}"
            );
            let frames = stream.frames();
            assert_eq!(frames.len(), 2, "requested {requested}");
            match &frames[0] {
                AuthFrame::Challenge {
                    key_id,
                    server_nonce,
                } => {
                    assert_eq!(*key_id, expected_echo, "requested {requested}");
                    assert!(!is_zero_nonce(server_nonce));
                }
                other => panic!("expected Challenge, got {other:?}"),
            }
            assert_eq!(frames[1], AuthFrame::Reject);
        }

        // Unknown users receive a plausible non-zero echo for a current-key
        // request and the requested id for an explicit request, then reject.
        for (requested, expected_echo) in [
            (PskKeyId::CURRENT, PskKeyId(1)),
            (PskKeyId(77), PskKeyId(77)),
        ] {
            let mut input = encode(&AuthFrame::Hello {
                method: AuthMethod::Psk,
                name: "mallory".to_owned(),
                client_nonce: nonce(0x22),
                key_id: requested,
            });
            input.extend_from_slice(&encode(&AuthFrame::Response { mac: [0xCD; 32] }));
            let mut stream = MockStream::new(input);
            let err = run_server_with(&mut stream, &auth, &limiter).unwrap_err();
            assert!(matches!(err, SecureError::AuthFailed));
            let frames = stream.frames();
            assert_eq!(frames.len(), 2);
            assert!(matches!(
                &frames[0],
                AuthFrame::Challenge { key_id, .. } if *key_id == expected_echo
            ));
            assert_eq!(frames[1], AuthFrame::Reject);
        }

        // After retiring the old key its id still receives a Challenge echo
        // and a uniform AuthFailed (dummy HMAC), never a connection.
        let mut rotating = AuthStore::new();
        rotating.insert("alice", SECRET_A).unwrap();
        let first = PskKeyId(1);
        let second = rotating.rotate_psk("alice", SECRET_B).unwrap();
        assert!(matches!(rotating.retire_psk("alice", first), Ok(true)));
        let auth = ServerAuth::psk(rotating);
        let mut input = encode(&AuthFrame::Hello {
            method: AuthMethod::Psk,
            name: "alice".to_owned(),
            client_nonce: nonce(0x23),
            key_id: first,
        });
        input.extend_from_slice(&encode(&AuthFrame::Response { mac: [0xEF; 32] }));
        let mut stream = MockStream::new(input);
        let err = run_server_with(&mut stream, &auth, &limiter).unwrap_err();
        assert!(matches!(err, SecureError::AuthFailed));
        let frames = stream.frames();
        assert_eq!(frames.len(), 2);
        assert!(matches!(
            &frames[0],
            AuthFrame::Challenge { key_id, .. } if *key_id == first
        ));
        assert_eq!(frames[1], AuthFrame::Reject);
        // The current key id is still the rotated one.
        assert_eq!(
            auth.psk_store()
                .unwrap()
                .resolve_key("alice", PskKeyId::CURRENT),
            Some((second, &SECRET_B))
        );
    }

    fn run_server_with(
        stream: &mut MockStream,
        auth: &ServerAuth,
        limiter: &Mutex<RateLimiter>,
    ) -> Result<String, SecureError> {
        authenticate_server(stream, auth, MAX_AUTH_FRAME_BYTES, limiter, test_peer())
    }

    #[test]
    fn server_rejects_oversized_len_before_body() {
        let auth = psk_auth(&[("alice", SECRET_A)]);
        let limiter = test_limiter();
        let mut declared = Vec::new();
        declared.extend_from_slice(&700u16.to_le_bytes());
        let mut stream = MockStream::new(declared);
        assert!(matches!(
            run_server(&mut stream, &auth, &limiter),
            Err(SecureError::Auth(AuthError::FrameTooLarge { len: 702, .. }))
        ));
    }

    #[test]
    fn password_server_accepts_correct_password_and_rejects_others_uniformly() {
        let auth = password_auth(&[("alice", "correct horse battery")]);
        let limiter = test_limiter();

        // Success: Challenge, then PasswordAccept echoing the challenge nonce.
        let client_nonce = nonce(0x42);
        let mut input = encode(&AuthFrame::Hello {
            method: AuthMethod::Password,
            name: "alice".to_owned(),
            client_nonce,
            key_id: PskKeyId::CURRENT,
        });
        input.extend_from_slice(&encode(&AuthFrame::PasswordResponse {
            password: Zeroizing::new(b"correct horse battery".to_vec()),
        }));
        let mut stream = MockStream::new(input);
        let name = run_server(&mut stream, &auth, &limiter).expect("valid password");
        assert_eq!(name, "alice");
        let frames = stream.frames();
        assert_eq!(frames.len(), 2);
        let server_nonce = match &frames[0] {
            AuthFrame::Challenge {
                key_id,
                server_nonce,
            } => {
                assert_eq!(*key_id, PskKeyId::CURRENT);
                assert!(!is_zero_nonce(server_nonce));
                *server_nonce
            }
            other => panic!("expected Challenge, got {other:?}"),
        };
        assert_eq!(frames[1], AuthFrame::PasswordAccept { server_nonce });

        // Wrong password, unknown user, and short password (policy min 8) all
        // yield Challenge + generic Reject and AuthFailed.
        let cases: [(&str, &str); 3] = [
            ("alice", "wrong horse battery"),
            ("mallory", "correct horse battery"),
            ("alice", "short"),
        ];
        for (user, password) in cases {
            let mut input = encode(&AuthFrame::Hello {
                method: AuthMethod::Password,
                name: user.to_owned(),
                client_nonce: nonce(0x43),
                key_id: PskKeyId::CURRENT,
            });
            input.extend_from_slice(&encode(&AuthFrame::PasswordResponse {
                password: Zeroizing::new(password.as_bytes().to_vec()),
            }));
            let mut stream = MockStream::new(input);
            let err = run_server(&mut stream, &auth, &limiter).unwrap_err();
            assert!(
                matches!(err, SecureError::AuthFailed),
                "case {user}/{password}"
            );
            let frames = stream.frames();
            assert_eq!(frames.len(), 2);
            assert!(matches!(frames[0], AuthFrame::Challenge { .. }));
            assert_eq!(frames[1], AuthFrame::Reject);
        }

        // A PSK Response where the password belongs is a protocol error.
        let mut input = encode(&AuthFrame::Hello {
            method: AuthMethod::Password,
            name: "alice".to_owned(),
            client_nonce: nonce(0x44),
            key_id: PskKeyId::CURRENT,
        });
        input.extend_from_slice(&encode(&AuthFrame::Response { mac: [0x55; 32] }));
        let mut stream = MockStream::new(input);
        assert!(matches!(
            run_server(&mut stream, &auth, &limiter),
            Err(SecureError::Auth(AuthError::UnexpectedFrame {
                expected: "PasswordResponse",
                found: "Response"
            }))
        ));
    }

    #[test]
    fn method_mismatch_is_rejected_before_challenge() {
        let limiter = test_limiter();

        // PSK-only server receives a password Hello.
        let psk_only = psk_auth(&[("alice", SECRET_A)]);
        let mut input = encode(&AuthFrame::Hello {
            method: AuthMethod::Password,
            name: "alice".to_owned(),
            client_nonce: nonce(0x51),
            key_id: PskKeyId::CURRENT,
        });
        input.extend_from_slice(&encode(&AuthFrame::PasswordResponse {
            password: Zeroizing::new(b"correct horse".to_vec()),
        }));
        let mut stream = MockStream::new(input);
        let err = run_server(&mut stream, &psk_only, &limiter).unwrap_err();
        assert!(matches!(
            err,
            SecureError::Auth(AuthError::MethodMismatch {
                expected: "Psk",
                requested: "Password"
            })
        ));
        let frames = stream.frames();
        assert_eq!(frames, vec![AuthFrame::Reject]);

        // Password-only server receives a PSK Hello.
        let password_only = password_auth(&[("alice", "correct horse")]);
        let mut input = encode(&AuthFrame::Hello {
            method: AuthMethod::Psk,
            name: "alice".to_owned(),
            client_nonce: nonce(0x52),
            key_id: PskKeyId::CURRENT,
        });
        input.extend_from_slice(&encode(&AuthFrame::Response { mac: [0x11; 32] }));
        let mut stream = MockStream::new(input);
        let err = run_server(&mut stream, &password_only, &limiter).unwrap_err();
        assert!(matches!(
            err,
            SecureError::Auth(AuthError::MethodMismatch {
                expected: "Password",
                requested: "Psk"
            })
        ));
        let frames = stream.frames();
        assert_eq!(frames, vec![AuthFrame::Reject]);

        // PskOrPassword dispatches to the selected store.
        let both = ServerAuth::psk_or_password(
            {
                let mut store = AuthStore::new();
                store.insert("alice", SECRET_A).unwrap();
                store
            },
            {
                let mut store = PasswordStore::with_policy(test_password_policy()).unwrap();
                store.set_password("bob", "correct horse battery").unwrap();
                store
            },
        );
        let mut input = encode(&AuthFrame::Hello {
            method: AuthMethod::Password,
            name: "bob".to_owned(),
            client_nonce: nonce(0x53),
            key_id: PskKeyId::CURRENT,
        });
        input.extend_from_slice(&encode(&AuthFrame::PasswordResponse {
            password: Zeroizing::new(b"correct horse battery".to_vec()),
        }));
        let mut stream = MockStream::new(input);
        assert_eq!(run_server(&mut stream, &both, &limiter).unwrap(), "bob");

        // A password Hello naming a PSK-only user cannot fall back to PSK.
        let mut input = encode(&AuthFrame::Hello {
            method: AuthMethod::Password,
            name: "alice".to_owned(),
            client_nonce: nonce(0x54),
            key_id: PskKeyId::CURRENT,
        });
        input.extend_from_slice(&encode(&AuthFrame::PasswordResponse {
            password: Zeroizing::new(b"whatever password".to_vec()),
        }));
        let mut stream = MockStream::new(input);
        assert!(matches!(
            run_server(&mut stream, &both, &limiter),
            Err(SecureError::AuthFailed)
        ));
    }

    #[test]
    fn rate_limit_is_checked_after_hello_before_challenge_and_verification() {
        let config = RateLimitConfig {
            max_failures: 1,
            base_backoff: Duration::from_secs(5),
            max_backoff: Duration::from_secs(10),
            ..RateLimitConfig::default()
        };
        let mut limiter = RateLimiter::new(config).expect("config");
        let now = Instant::now();
        limiter.record_failure(test_peer(), Some("alice"), now);
        let limiter = Mutex::new(limiter);

        // Even the correct password is rejected: the limiter check happens
        // before Challenge and before Argon2id verification, and the server
        // emits only the generic Reject.
        let auth = password_auth(&[("alice", "correct horse battery")]);
        let mut input = encode(&AuthFrame::Hello {
            method: AuthMethod::Password,
            name: "alice".to_owned(),
            client_nonce: nonce(0x61),
            key_id: PskKeyId::CURRENT,
        });
        input.extend_from_slice(&encode(&AuthFrame::PasswordResponse {
            password: Zeroizing::new(b"correct horse battery".to_vec()),
        }));
        let mut stream = MockStream::new(input);
        let err = run_server(&mut stream, &auth, &limiter).unwrap_err();
        assert!(
            matches!(err, SecureError::RateLimited { retry_after } if retry_after > Duration::ZERO && retry_after <= Duration::from_secs(5)),
            "got {err:?}"
        );
        let frames = stream.frames();
        assert_eq!(frames, vec![AuthFrame::Reject], "no Challenge may be sent");
        // The limiter was not extended or cleared by the rejected attempt.
        let after = lock_limiter(&limiter)
            .check(test_peer(), Some("alice"), now)
            .unwrap_err();
        assert_eq!(after.retry_after, Duration::from_secs(5));

        // A PSK server locked for the username behaves the same way.
        let psk = psk_auth(&[("alice", SECRET_A)]);
        let mut input = encode(&AuthFrame::Hello {
            method: AuthMethod::Psk,
            name: "alice".to_owned(),
            client_nonce: nonce(0x62),
            key_id: PskKeyId::CURRENT,
        });
        input.extend_from_slice(&encode(&AuthFrame::Response { mac: [0x11; 32] }));
        let mut stream = MockStream::new(input);
        let err = run_server(&mut stream, &psk, &limiter).unwrap_err();
        assert!(matches!(err, SecureError::RateLimited { .. }));
        assert_eq!(stream.frames(), vec![AuthFrame::Reject]);
    }

    #[test]
    fn server_records_failures_and_success_in_the_rate_limiter() {
        let config = RateLimitConfig {
            max_failures: 2,
            window: Duration::from_secs(60),
            base_backoff: Duration::from_secs(60),
            max_backoff: Duration::from_secs(120),
            max_entries: 16,
        };
        let limiter = Mutex::new(RateLimiter::new(config).expect("config"));
        let auth = password_auth(&[("alice", "correct horse battery")]);

        // Two failures (wrong password twice) reach max_failures=2 and lock
        // both the peer IP bucket and the alice username bucket.
        for (user, password) in [
            ("alice", "wrong horse battery"),
            ("alice", "wrong horse battery"),
        ] {
            let mut input = encode(&AuthFrame::Hello {
                method: AuthMethod::Password,
                name: user.to_owned(),
                client_nonce: nonce(0x71),
                key_id: PskKeyId::CURRENT,
            });
            input.extend_from_slice(&encode(&AuthFrame::PasswordResponse {
                password: Zeroizing::new(password.as_bytes().to_vec()),
            }));
            let mut stream = MockStream::new(input);
            assert!(matches!(
                run_server(&mut stream, &auth, &limiter),
                Err(SecureError::AuthFailed)
            ));
        }
        let other_peer = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));
        let check = |peer: IpAddr, username: Option<&str>| {
            lock_limiter(&limiter)
                .check(peer, username, Instant::now())
                .map_err(|limited| limited.retry_after)
        };
        assert!(check(test_peer(), None).is_err());
        assert!(check(test_peer(), Some("alice")).is_err());
        // The username bucket is global across peers; other users are not
        // affected.
        assert!(check(other_peer, Some("alice")).is_err());
        assert!(check(other_peer, Some("mallory")).is_ok());

        // A fresh limiter: success clears the failure counters.
        let limiter = Mutex::new(
            RateLimiter::new(RateLimitConfig {
                max_failures: 2,
                window: Duration::from_secs(60),
                base_backoff: Duration::from_secs(60),
                max_backoff: Duration::from_secs(120),
                max_entries: 16,
            })
            .expect("config"),
        );
        let fail = |limiter: &Mutex<RateLimiter>| {
            let mut input = encode(&AuthFrame::Hello {
                method: AuthMethod::Password,
                name: "alice".to_owned(),
                client_nonce: nonce(0x72),
                key_id: PskKeyId::CURRENT,
            });
            input.extend_from_slice(&encode(&AuthFrame::PasswordResponse {
                password: Zeroizing::new(b"wrong horse battery".to_vec()),
            }));
            let mut stream = MockStream::new(input);
            assert!(matches!(
                run_server(&mut stream, &auth, limiter),
                Err(SecureError::AuthFailed)
            ));
        };
        let succeed = |limiter: &Mutex<RateLimiter>| {
            let mut input = encode(&AuthFrame::Hello {
                method: AuthMethod::Password,
                name: "alice".to_owned(),
                client_nonce: nonce(0x73),
                key_id: PskKeyId::CURRENT,
            });
            input.extend_from_slice(&encode(&AuthFrame::PasswordResponse {
                password: Zeroizing::new(b"correct horse battery".to_vec()),
            }));
            let mut stream = MockStream::new(input);
            assert_eq!(run_server(&mut stream, &auth, limiter).unwrap(), "alice");
        };
        fail(&limiter);
        succeed(&limiter); // clears the IP and alice buckets
        fail(&limiter);
        succeed(&limiter);
        fail(&limiter);
        succeed(&limiter);
        assert!(lock_limiter(&limiter).is_empty());
    }

    #[test]
    fn malformed_password_frames_do_not_panic_server_or_client() {
        // Truncated Hello / PasswordResponse / garbage after the prefix.
        let auth = password_auth(&[("alice", "correct horse battery")]);
        let limiter = test_limiter();
        let garbage: Vec<Vec<u8>> = vec![
            vec![0x00],
            vec![0xFF, 0xFF, 0x01, 0x02, 0x01, 0x01],
            vec![0x02, 0x00, KIND_HELLO, 0x01],
            raw_frame(KIND_HELLO, AUTH_VERSION, &[METHOD_PASSWORD]),
            raw_frame(
                KIND_HELLO,
                AUTH_VERSION,
                &hello_payload(9, b"alice", &nonce(1)),
            ),
            // Declared body longer than the cap.
            vec![0xF0, 0xFF, KIND_HELLO, AUTH_VERSION],
            // Hello followed by a truncated PasswordResponse.
            {
                let mut v = encode(&AuthFrame::Hello {
                    method: AuthMethod::Password,
                    name: "alice".to_owned(),
                    client_nonce: nonce(1),
                    key_id: PskKeyId::CURRENT,
                });
                v.extend_from_slice(&[0x10, 0x00, KIND_PASSWORD_RESPONSE, AUTH_VERSION, b'x']);
                v
            },
            // Hello followed by an oversized password field.
            {
                let mut v = encode(&AuthFrame::Hello {
                    method: AuthMethod::Password,
                    name: "alice".to_owned(),
                    client_nonce: nonce(1),
                    key_id: PskKeyId::CURRENT,
                });
                v.extend_from_slice(&raw_frame(
                    KIND_PASSWORD_RESPONSE,
                    AUTH_VERSION,
                    &[b'x'; MAX_PASSWORD_BYTES + 1],
                ));
                v
            },
        ];
        for input in garbage {
            let mut stream = MockStream::new(input);
            let result = run_server(&mut stream, &auth, &limiter);
            assert!(result.is_err(), "malformed input must never authenticate");
        }

        // A PasswordAccept with a wrong status or truncated body never yields
        // a connection for the client.
        let creds = PasswordCredentials::new("alice", "correct horse battery").unwrap();
        let bad_accepts: Vec<Vec<u8>> = vec![
            raw_frame(KIND_PASSWORD_ACCEPT, AUTH_VERSION, &[1, 2, 3]),
            {
                let mut payload = vec![2u8];
                payload.extend_from_slice(&nonce(1));
                raw_frame(KIND_PASSWORD_ACCEPT, AUTH_VERSION, &payload)
            },
            vec![0xFF, 0xFF, KIND_PASSWORD_ACCEPT, AUTH_VERSION],
        ];
        for bad in bad_accepts {
            let mut input = encode(&AuthFrame::Challenge {
                key_id: PskKeyId::CURRENT,
                server_nonce: nonce(1),
            });
            input.extend_from_slice(&bad);
            let mut stream = MockStream::new(input);
            assert!(
                authenticate_client_password(&mut stream, &creds, MAX_AUTH_FRAME_BYTES).is_err()
            );
        }
    }

    #[test]
    fn minimum_frame_cap_fits_psk_hello_and_password_frames() {
        // A 64-byte username PSK Hello exactly fills MIN_AUTH_FRAME_BYTES.
        let name = "u".repeat(MAX_USERNAME_LEN);
        let hello = encode(&AuthFrame::Hello {
            method: AuthMethod::Psk,
            name: name.clone(),
            client_nonce: nonce(1),
            key_id: PskKeyId::CURRENT,
        });
        assert_eq!(hello.len(), MIN_AUTH_FRAME_BYTES);
        // Password frames fit in the default 512-byte cap.
        let max_password = encode(&AuthFrame::PasswordResponse {
            password: Zeroizing::new(vec![b'p'; MAX_PASSWORD_BYTES]),
        });
        assert!(max_password.len() <= MAX_AUTH_FRAME_BYTES);
        assert_eq!(max_password.len(), 2 + 2 + MAX_PASSWORD_BYTES);
        let accept = encode(&AuthFrame::PasswordAccept {
            server_nonce: nonce(2),
        });
        assert_eq!(accept.len(), 2 + 2 + 1 + NONCE_LEN);
        let challenge = encode(&AuthFrame::Challenge {
            key_id: PskKeyId(1),
            server_nonce: nonce(3),
        });
        assert_eq!(challenge.len(), 2 + 2 + KEY_ID_LEN + NONCE_LEN);
    }
}
