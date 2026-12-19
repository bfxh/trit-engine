//! Argon2id password authentication: bounded PHC-string store, password
//! policy, client credentials, and uniform-work verification.
//!
//! # Storage and hashing
//!
//! [`PasswordStore`] maps validated usernames to PHC strings produced by
//! Argon2id version 19 (`$argon2id$v=19$m=...$salt$hash`) with a 32-byte
//! output. Passwords are hashed with the parameters from
//! [`PasswordPolicy::hasher`]; the production default is Argon2id v19 with
//! `m = 19456 KiB` (19 MiB), `t = 2`, `p = 1` (the OWASP-recommended profile
//! and the `argon2` crate default). Salt generation uses the operating
//! system's secure random source through the `argon2`/`password-hash` crate.
//! Lower-cost [`PasswordHasherConfig`] values exist so tests stay fast; they
//! weaken resistance to offline cracking and must not be used in production.
//!
//! Password length is measured in bytes and defaults to `8..=128` bytes
//! ([`DEFAULT_PASSWORD_MIN_BYTES`], [`DEFAULT_PASSWORD_MAX_BYTES`]); the hard
//! upper bound [`MAX_PASSWORD_BYTES`] keeps every password inside one
//! authentication frame. Passwords may contain Unicode and spaces; usernames
//! follow [`crate::validate_username`].
//!
//! # Uniform verification work
//!
//! Each store generates one dummy Argon2id hash at construction time from a
//! random 32-byte secret and a random salt using the configured parameters,
//! and keeps it private. [`PasswordStore::verify_password`] always performs
//! one Argon2id verification: unknown users are verified against the dummy
//! hash, and out-of-policy password lengths are still verified against the
//! stored (or dummy) hash before being rejected. The result is only accepted
//! when the user exists, the password length is within policy, and the hash
//! matched. This makes unknown-user and wrong-password failures do the same
//! expensive work and return the same generic failure to the peer.
//!
//! # Replacement and bounds
//!
//! [`PasswordStore::set_password`] and [`PasswordStore::set_hash`] replace an
//! existing user's hash (this is an explicit update, unlike
//! [`crate::AuthStore::insert`], which rejects duplicates). Adding a new user
//! beyond the store capacity fails with [`SecureError::PasswordStoreFull`].
//! The `Debug` implementations of [`PasswordStore`] and
//! [`PasswordCredentials`] never print usernames of stored entries, password
//! hashes, or password bytes.

use std::collections::BTreeMap;
use std::fmt;

use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use argon2::{Algorithm, Argon2, Params, Version};
use ring::rand::{SecureRandom, SystemRandom};
use zeroize::Zeroizing;

use crate::auth::{validate_username, DEFAULT_MAX_USERS};
use crate::error::SecureError;

/// Hard upper bound for a password in bytes (and the largest accepted
/// `PasswordPolicy::max_bytes`). Keeps password frames well inside
/// `MAX_AUTH_FRAME_BYTES`.
pub const MAX_PASSWORD_BYTES: usize = 128;
/// Default minimum password length in bytes.
pub const DEFAULT_PASSWORD_MIN_BYTES: usize = 8;
/// Default maximum password length in bytes.
pub const DEFAULT_PASSWORD_MAX_BYTES: usize = 128;
/// Default Argon2id memory cost in KiB (19 MiB).
pub const DEFAULT_ARGON2_M_COST_KIB: u32 = 19 * 1024;
/// Default Argon2id iterations.
pub const DEFAULT_ARGON2_T_COST: u32 = 2;
/// Default Argon2id parallelism (lanes).
pub const DEFAULT_ARGON2_P_COST: u32 = 1;

/// Upper bound for accepted Argon2 memory cost in KiB (1 GiB), so a PHC
/// string imported through [`PasswordStore::set_hash`] cannot request an
/// absurd allocation during verification.
const MAX_ARGON2_M_COST_KIB: u32 = 1024 * 1024;
/// Upper bound for accepted Argon2 iterations.
const MAX_ARGON2_T_COST: u32 = 1024;
/// Upper bound for accepted Argon2 parallelism.
const MAX_ARGON2_P_COST: u32 = 64;
/// Argon2id digest length required for stored and imported hashes.
const PASSWORD_HASH_LEN: usize = 32;
/// Argon2 version 19 (`0x13`) as encoded in PHC strings.
const ARGON2_VERSION_V0X13: u32 = 19;
/// Maximum accepted PHC string length handed to [`PasswordStore::set_hash`].
const MAX_PHC_LEN: usize = 512;

/// Argon2id hashing cost parameters.
///
/// [`PasswordHasherConfig::default`] is the production profile: Argon2id
/// version 19 with `m = 19456 KiB`, `t = 2`, `p = 1`. Lower values (for
/// example `m = 8`, `t = 1`, `p = 1`) are accepted so tests run quickly, but
/// they weaken offline brute-force resistance and must not be used in
/// production. All bounds are enforced by [`PasswordHasherConfig::validate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PasswordHasherConfig {
    /// Memory cost in KiB. Must be at least `8 * p_cost` (and at least 8).
    pub m_cost_kib: u32,
    /// Number of passes (iterations). Must be at least 1.
    pub t_cost: u32,
    /// Degree of parallelism (lanes). Must be between 1 and 64.
    pub p_cost: u32,
}

impl Default for PasswordHasherConfig {
    fn default() -> Self {
        Self {
            m_cost_kib: DEFAULT_ARGON2_M_COST_KIB,
            t_cost: DEFAULT_ARGON2_T_COST,
            p_cost: DEFAULT_ARGON2_P_COST,
        }
    }
}

impl PasswordHasherConfig {
    /// Build explicit parameters. Values are not checked until
    /// [`PasswordHasherConfig::validate`] (or a store constructor) runs.
    pub const fn new(m_cost_kib: u32, t_cost: u32, p_cost: u32) -> Self {
        Self {
            m_cost_kib,
            t_cost,
            p_cost,
        }
    }

    /// Check that the parameters are valid Argon2id parameters within the
    /// accepted bounds.
    pub fn validate(&self) -> Result<(), SecureError> {
        if self.m_cost_kib < Params::MIN_M_COST || self.m_cost_kib > MAX_ARGON2_M_COST_KIB {
            return Err(SecureError::InvalidConfig(format!(
                "Argon2 m_cost_kib must be between {} and {MAX_ARGON2_M_COST_KIB}",
                Params::MIN_M_COST
            )));
        }
        if self.t_cost < Params::MIN_T_COST || self.t_cost > MAX_ARGON2_T_COST {
            return Err(SecureError::InvalidConfig(format!(
                "Argon2 t_cost must be between {} and {MAX_ARGON2_T_COST}",
                Params::MIN_T_COST
            )));
        }
        if self.p_cost < Params::MIN_P_COST || self.p_cost > MAX_ARGON2_P_COST {
            return Err(SecureError::InvalidConfig(format!(
                "Argon2 p_cost must be between {} and {MAX_ARGON2_P_COST}",
                Params::MIN_P_COST
            )));
        }
        if self.m_cost_kib < self.p_cost.saturating_mul(8) {
            return Err(SecureError::InvalidConfig(
                "Argon2 m_cost_kib must be at least 8 times p_cost".to_owned(),
            ));
        }
        self.params().map(|_| ())
    }

    fn params(&self) -> Result<Params, SecureError> {
        Params::new(self.m_cost_kib, self.t_cost, self.p_cost, None).map_err(|error| {
            SecureError::InvalidConfig(format!("invalid Argon2 parameters: {error}"))
        })
    }

    /// Build a fresh Argon2id v19 hasher. The algorithm and version are
    /// pinned; only the cost parameters come from this configuration.
    fn argon2(&self) -> Result<Argon2<'static>, SecureError> {
        self.validate()?;
        Ok(Argon2::new(
            Algorithm::Argon2id,
            Version::V0x13,
            self.params()?,
        ))
    }
}

/// Password length bounds and hashing parameters enforced by a
/// [`PasswordStore`].
///
/// [`PasswordPolicy::default`] allows `8..=128` bytes and uses the production
/// [`PasswordHasherConfig::default`]. Lengths are UTF-8 byte counts; spaces
/// and Unicode characters are allowed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasswordPolicy {
    /// Minimum accepted password length in bytes. Must be at least 1.
    pub min_bytes: usize,
    /// Maximum accepted password length in bytes. Must be in
    /// `min_bytes..=MAX_PASSWORD_BYTES`.
    pub max_bytes: usize,
    /// Argon2id parameters for newly hashed passwords.
    pub hasher: PasswordHasherConfig,
}

impl Default for PasswordPolicy {
    fn default() -> Self {
        Self {
            min_bytes: DEFAULT_PASSWORD_MIN_BYTES,
            max_bytes: DEFAULT_PASSWORD_MAX_BYTES,
            hasher: PasswordHasherConfig::default(),
        }
    }
}

impl PasswordPolicy {
    /// Check that the length bounds and hasher parameters are valid.
    pub fn validate(&self) -> Result<(), SecureError> {
        if self.min_bytes == 0 {
            return Err(SecureError::InvalidConfig(
                "password min_bytes must be at least 1".to_owned(),
            ));
        }
        if self.max_bytes == 0 || self.max_bytes > MAX_PASSWORD_BYTES {
            return Err(SecureError::InvalidConfig(format!(
                "password max_bytes must be between 1 and {MAX_PASSWORD_BYTES}"
            )));
        }
        if self.min_bytes > self.max_bytes {
            return Err(SecureError::InvalidConfig(
                "password min_bytes must not exceed max_bytes".to_owned(),
            ));
        }
        self.hasher.validate()
    }

    fn check_password(&self, password: &str) -> Result<(), SecureError> {
        let len = password.len();
        if len < self.min_bytes || len > self.max_bytes {
            return Err(SecureError::InvalidPassword);
        }
        Ok(())
    }
}

fn invalid_hash(reason: &'static str) -> SecureError {
    SecureError::InvalidPasswordHash(reason.to_owned())
}

fn hash_with(argon2: &Argon2<'_>, password: &[u8]) -> Result<String, SecureError> {
    let hash = argon2
        .hash_password(password)
        .map_err(|error| SecureError::Crypto(format!("password hashing failed: {error}")))?;
    Ok(hash.to_string())
}

fn verify_with(argon2: &Argon2<'_>, password: &[u8], phc_hash: &str) -> bool {
    match PasswordHash::new(phc_hash) {
        Ok(parsed) => argon2.verify_password(password, &parsed).is_ok(),
        Err(_) => false,
    }
}

fn make_dummy_hash(argon2: &Argon2<'_>) -> Result<String, SecureError> {
    let random = SystemRandom::new();
    let mut secret = Zeroizing::new([0u8; 32]);
    random
        .fill(&mut secret[..])
        .map_err(|_| SecureError::Crypto("system random source failed".to_owned()))?;
    hash_with(argon2, &secret[..])
}

/// Validate an imported PHC string strictly: Argon2id, version 19, explicit
/// `m`/`t`/`p` within bounds, a salt, and a 32-byte digest. Error messages
/// never include the PHC string itself.
fn validate_phc(phc_hash: &str) -> Result<(), SecureError> {
    if phc_hash.is_empty() || phc_hash.len() > MAX_PHC_LEN {
        return Err(invalid_hash("PHC string is empty or too long"));
    }
    let parsed = PasswordHash::new(phc_hash).map_err(|_| invalid_hash("malformed PHC string"))?;
    if parsed.algorithm.as_str() != "argon2id" {
        return Err(invalid_hash("only Argon2id hashes are accepted"));
    }
    if parsed.version != Some(ARGON2_VERSION_V0X13) {
        return Err(invalid_hash(
            "only Argon2 version 19 (0x13) hashes are accepted",
        ));
    }
    if parsed.salt.is_none() {
        return Err(invalid_hash("PHC string has no salt"));
    }
    let Some(output) = &parsed.hash else {
        return Err(invalid_hash("PHC string has no hash output"));
    };
    if output.len() != PASSWORD_HASH_LEN {
        return Err(invalid_hash("Argon2id hash output must be 32 bytes"));
    }
    let m = parsed
        .params
        .get_decimal("m")
        .ok_or_else(|| invalid_hash("PHC string has no valid m parameter"))?;
    let t = parsed
        .params
        .get_decimal("t")
        .ok_or_else(|| invalid_hash("PHC string has no valid t parameter"))?;
    let p = parsed
        .params
        .get_decimal("p")
        .ok_or_else(|| invalid_hash("PHC string has no valid p parameter"))?;
    let params = Params::new(m, t, p, Some(PASSWORD_HASH_LEN))
        .map_err(|_| invalid_hash("Argon2 parameters are invalid"))?;
    if params.m_cost() > MAX_ARGON2_M_COST_KIB
        || params.t_cost() > MAX_ARGON2_T_COST
        || params.p_cost() > MAX_ARGON2_P_COST
    {
        return Err(invalid_hash("Argon2 parameters exceed the accepted bounds"));
    }
    // Parses every parameter in the PHC string (rejecting unknown ones) and
    // derives the output length from the encoded digest.
    let parsed_params = Params::try_from(&parsed)
        .map_err(|_| invalid_hash("PHC string parameters are unsupported"))?;
    if parsed_params.m_cost() != m
        || parsed_params.t_cost() != t
        || parsed_params.p_cost() != p
        || parsed_params.output_len() != Some(PASSWORD_HASH_LEN)
    {
        return Err(invalid_hash("PHC string parameters are inconsistent"));
    }
    Ok(())
}

/// Bounded, in-memory map from username to an Argon2id PHC hash string.
///
/// The store holds at most `capacity` users ([`DEFAULT_MAX_USERS`] for
/// [`PasswordStore::new`] and [`PasswordStore::with_policy`]). Setting a new
/// user into a full store fails with [`SecureError::PasswordStoreFull`];
/// setting an existing username replaces its hash and is always allowed.
///
/// The dummy hash used for uniform verification of unknown users is generated
/// once at construction from random bytes with the store's hasher parameters.
/// Stored hashes are validated PHC strings and are never printed by `Debug`;
/// there is no accessor that returns a stored hash. Hashes are not secret in
/// the same sense as passwords, but they are treated as sensitive and are not
/// exposed or zeroized on removal.
///
/// The store is `Clone` so [`crate::SecureServer`] can keep an authoritative
/// snapshot behind `Arc` and clone it copy-on-write when rotating credentials;
/// callers only ever receive cloned/immutable views.
#[derive(Clone)]
pub struct PasswordStore {
    entries: BTreeMap<String, String>,
    capacity: usize,
    policy: PasswordPolicy,
    dummy_hash: String,
}

impl PasswordStore {
    /// Create an empty store with capacity [`DEFAULT_MAX_USERS`] and
    /// [`PasswordPolicy::default`] (production Argon2id parameters).
    ///
    /// # Errors
    ///
    /// Only a system random source failure while generating the dummy hash
    /// can fail this call.
    pub fn new() -> Result<Self, SecureError> {
        Self::with_capacity_and_policy(DEFAULT_MAX_USERS, PasswordPolicy::default())
    }

    /// Create an empty store accepting at most `capacity` users with the
    /// default policy. `capacity` is a bound on stored entries, not a
    /// preallocation hint; capacity `0` rejects every insertion.
    pub fn with_capacity(capacity: usize) -> Result<Self, SecureError> {
        Self::with_capacity_and_policy(capacity, PasswordPolicy::default())
    }

    /// Create an empty store with [`DEFAULT_MAX_USERS`] capacity and an
    /// explicit policy.
    pub fn with_policy(policy: PasswordPolicy) -> Result<Self, SecureError> {
        Self::with_capacity_and_policy(DEFAULT_MAX_USERS, policy)
    }

    /// Create an empty store with an explicit capacity and policy.
    ///
    /// The policy is validated first; invalid bounds or invalid Argon2
    /// parameters fail with [`SecureError::InvalidConfig`]. The dummy hash is
    /// generated with the policy's hasher parameters.
    pub fn with_capacity_and_policy(
        capacity: usize,
        policy: PasswordPolicy,
    ) -> Result<Self, SecureError> {
        policy.validate()?;
        let argon2 = policy.hasher.argon2()?;
        let dummy_hash = make_dummy_hash(&argon2)?;
        Ok(Self {
            entries: BTreeMap::new(),
            capacity,
            policy,
            dummy_hash,
        })
    }

    /// Maximum number of users the store accepts.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Number of stored users.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the store contains no users.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The password policy enforced by this store.
    pub fn policy(&self) -> &PasswordPolicy {
        &self.policy
    }

    /// Whether `password` satisfies this store's length policy.
    pub(crate) fn password_within_policy(&self, password: &str) -> bool {
        self.policy.check_password(password).is_ok()
    }

    /// Hash `password` with the store's configured Argon2id parameters and a
    /// fresh random salt, returning a PHC string suitable for
    /// [`PasswordStore::set_hash`].
    ///
    /// Fails with [`SecureError::InvalidPassword`] if `password` is outside
    /// the store's policy bounds.
    pub fn hash_password(&self, password: &str) -> Result<String, SecureError> {
        self.policy.check_password(password)?;
        let argon2 = self.policy.hasher.argon2()?;
        hash_with(&argon2, password.as_bytes())
    }

    /// Set (or replace) `username`'s password.
    ///
    /// The username is validated with [`crate::validate_username`] and the
    /// password must be within the policy's byte bounds. An existing user's
    /// hash is replaced atomically with a fresh random salt; a new user into a
    /// full store fails with [`SecureError::PasswordStoreFull`]. On any error
    /// the store is unchanged.
    pub fn set_password(&mut self, username: &str, password: &str) -> Result<(), SecureError> {
        validate_username(username)?;
        self.policy.check_password(password)?;
        if !self.entries.contains_key(username) && self.entries.len() >= self.capacity {
            return Err(SecureError::PasswordStoreFull {
                limit: self.capacity,
            });
        }
        let argon2 = self.policy.hasher.argon2()?;
        let hash = hash_with(&argon2, password.as_bytes())?;
        self.entries.insert(username.to_owned(), hash);
        Ok(())
    }

    /// Set (or replace) `username`'s password from an existing Argon2id PHC
    /// string.
    ///
    /// The PHC string must parse, use Argon2id version 19 with explicit
    /// `m`/`t`/`p` parameters inside the accepted bounds, carry a salt, and
    /// encode a 32-byte digest. Invalid input fails with
    /// [`SecureError::InvalidPasswordHash`] and leaves the store unchanged.
    /// An existing user's hash is replaced; a new user into a full store fails
    /// with [`SecureError::PasswordStoreFull`]. Verification later uses the
    /// parameters encoded in the stored hash.
    pub fn set_hash(&mut self, username: &str, phc_hash: &str) -> Result<(), SecureError> {
        validate_username(username)?;
        validate_phc(phc_hash)?;
        if !self.entries.contains_key(username) && self.entries.len() >= self.capacity {
            return Err(SecureError::PasswordStoreFull {
                limit: self.capacity,
            });
        }
        self.entries
            .insert(username.to_owned(), phc_hash.to_owned());
        Ok(())
    }

    /// Remove a user, returning `true` if it was present.
    pub fn remove(&mut self, username: &str) -> bool {
        self.entries.remove(username).is_some()
    }

    /// Verify `password` for `username` with one Argon2id verification.
    ///
    /// Unknown users are verified against the store's dummy hash so the work
    /// performed does not depend on whether the user exists; either way the
    /// result is `false` unless the user exists, the password length is within
    /// policy, and the hash matches.
    pub fn verify_password(&self, username: &str, password: &str) -> bool {
        self.verify_password_bytes(username, password.as_bytes())
    }

    pub(crate) fn verify_password_bytes(&self, username: &str, password: &[u8]) -> bool {
        let stored = self.entries.get(username);
        let target = stored
            .map(String::as_str)
            .unwrap_or(self.dummy_hash.as_str());
        let verified = match self.policy.hasher.argon2() {
            Ok(argon2) => verify_with(&argon2, password, target),
            Err(_) => false,
        };
        let length_ok =
            password.len() >= self.policy.min_bytes && password.len() <= self.policy.max_bytes;
        stored.is_some() && length_ok && verified
    }
}

impl fmt::Debug for PasswordStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasswordStore")
            .field("len", &self.entries.len())
            .field("capacity", &self.capacity)
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

/// Client password credentials: a validated username and a password kept in
/// zeroizing memory.
///
/// The password is never exposed through `Debug` or any public accessor, is
/// not `Clone`, and is wiped when the value is dropped. It is only ever sent
/// by [`crate::SecureConnector::connect_password`] /
/// [`crate::SecureConnector::connect_with`] inside an established TLS session.
///
/// The client enforces only the hard bounds (non-empty, at most
/// [`MAX_PASSWORD_BYTES`] bytes); the server's [`PasswordPolicy`] decides
/// whether the password is acceptable.
pub struct PasswordCredentials {
    username: String,
    password: Zeroizing<Vec<u8>>,
}

impl PasswordCredentials {
    /// Build credentials for a validated username and non-empty password of at
    /// most [`MAX_PASSWORD_BYTES`] bytes.
    ///
    /// Fails with [`SecureError::InvalidUsername`] or
    /// [`SecureError::InvalidPassword`].
    pub fn new(username: &str, password: &str) -> Result<Self, SecureError> {
        validate_username(username)?;
        let bytes = password.as_bytes();
        if bytes.is_empty() || bytes.len() > MAX_PASSWORD_BYTES {
            return Err(SecureError::InvalidPassword);
        }
        Ok(Self {
            username: username.to_owned(),
            password: Zeroizing::new(bytes.to_vec()),
        })
    }

    /// The username these credentials belong to.
    pub fn username(&self) -> &str {
        &self.username
    }

    pub(crate) fn password(&self) -> &[u8] {
        &self.password
    }
}

impl fmt::Debug for PasswordCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasswordCredentials")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_policy() -> PasswordPolicy {
        PasswordPolicy {
            min_bytes: DEFAULT_PASSWORD_MIN_BYTES,
            max_bytes: DEFAULT_PASSWORD_MAX_BYTES,
            hasher: PasswordHasherConfig::new(8, 1, 1),
        }
    }

    fn test_store() -> PasswordStore {
        PasswordStore::with_policy(test_policy()).expect("test store")
    }

    #[test]
    fn defaults_are_the_documented_production_profile() {
        let policy = PasswordPolicy::default();
        assert_eq!(policy.min_bytes, 8);
        assert_eq!(policy.max_bytes, 128);
        assert_eq!(policy.hasher, PasswordHasherConfig::default());
        assert_eq!(policy.hasher.m_cost_kib, 19 * 1024);
        assert_eq!(policy.hasher.m_cost_kib, 19456);
        assert_eq!(policy.hasher.t_cost, 2);
        assert_eq!(policy.hasher.p_cost, 1);
        assert!(policy.validate().is_ok());
        assert_eq!(DEFAULT_ARGON2_M_COST_KIB, 19456);
        assert_eq!(DEFAULT_ARGON2_T_COST, 2);
        assert_eq!(DEFAULT_ARGON2_P_COST, 1);
        assert_eq!(DEFAULT_PASSWORD_MIN_BYTES, 8);
        assert_eq!(DEFAULT_PASSWORD_MAX_BYTES, 128);
        assert_eq!(MAX_PASSWORD_BYTES, 128);
    }

    #[test]
    fn policy_and_hasher_config_validation() {
        let good = test_policy();
        assert!(good.validate().is_ok());

        let mut bad = good.clone();
        bad.min_bytes = 0;
        assert!(matches!(bad.validate(), Err(SecureError::InvalidConfig(_))));
        bad = good.clone();
        bad.max_bytes = 0;
        assert!(matches!(bad.validate(), Err(SecureError::InvalidConfig(_))));
        bad = good.clone();
        bad.max_bytes = MAX_PASSWORD_BYTES + 1;
        assert!(matches!(bad.validate(), Err(SecureError::InvalidConfig(_))));
        bad = good.clone();
        bad.min_bytes = 10;
        bad.max_bytes = 9;
        assert!(matches!(bad.validate(), Err(SecureError::InvalidConfig(_))));

        let mut config = PasswordHasherConfig::default();
        assert!(config.validate().is_ok());
        config.m_cost_kib = 0;
        assert!(matches!(
            config.validate(),
            Err(SecureError::InvalidConfig(_))
        ));
        config = PasswordHasherConfig::default();
        config.m_cost_kib = 7;
        assert!(matches!(
            config.validate(),
            Err(SecureError::InvalidConfig(_))
        ));
        config = PasswordHasherConfig::default();
        config.m_cost_kib = MAX_ARGON2_M_COST_KIB + 1;
        assert!(matches!(
            config.validate(),
            Err(SecureError::InvalidConfig(_))
        ));
        config = PasswordHasherConfig::default();
        config.t_cost = 0;
        assert!(matches!(
            config.validate(),
            Err(SecureError::InvalidConfig(_))
        ));
        config = PasswordHasherConfig::default();
        config.p_cost = 0;
        assert!(matches!(
            config.validate(),
            Err(SecureError::InvalidConfig(_))
        ));
        config = PasswordHasherConfig::default();
        config.p_cost = 3;
        config.m_cost_kib = 16;
        assert!(matches!(
            config.validate(),
            Err(SecureError::InvalidConfig(_))
        ));

        assert!(matches!(
            PasswordStore::with_capacity_and_policy(4, bad),
            Err(SecureError::InvalidConfig(_))
        ));
        assert!(matches!(
            PasswordStore::with_policy(PasswordPolicy {
                hasher: PasswordHasherConfig::new(0, 1, 1),
                ..test_policy()
            }),
            Err(SecureError::InvalidConfig(_))
        ));
    }

    #[test]
    fn set_password_bounds_replacement_and_capacity() {
        let mut store = PasswordStore::with_capacity_and_policy(2, test_policy()).expect("store");
        assert!(store.is_empty());
        assert_eq!(store.len(), 0);
        assert_eq!(store.capacity(), 2);
        assert_eq!(store.policy(), &test_policy());

        // Invalid usernames and passwords leave the store untouched.
        for bad_user in ["", "bad name", "caf\u{e9}", "x".repeat(65).as_str()] {
            assert!(matches!(
                store.set_password(bad_user, "long enough password"),
                Err(SecureError::InvalidUsername)
            ));
        }
        for bad_password in ["", "1234567", "x".repeat(129).as_str()] {
            assert!(
                matches!(
                    store.set_password("alice", bad_password),
                    Err(SecureError::InvalidPassword)
                ),
                "password of {} bytes must be rejected",
                bad_password.len()
            );
        }
        assert!(store.is_empty());

        // Boundary lengths are accepted; Unicode and spaces are allowed.
        let eight = "12345678";
        store.set_password("alice", eight).expect("8 bytes ok");
        let max_ok = "p".repeat(128);
        store.set_password("bob", &max_ok).expect("128 bytes ok");
        assert_eq!(store.len(), 2);
        assert!(store.verify_password("alice", eight));
        assert!(store.verify_password("bob", &max_ok));
        assert!(!store.verify_password("alice", "12345679"));
        assert!(!store.verify_password("bob", "p"));

        // Capacity bounds new users but allows replacing existing ones.
        assert!(matches!(
            store.set_password("carol", "long enough password"),
            Err(SecureError::PasswordStoreFull { limit: 2 })
        ));
        assert_eq!(store.len(), 2);
        store
            .set_password("alice", "new p\u{e4}ssword with space")
            .expect("replacement allowed at capacity");
        assert_eq!(store.len(), 2);
        assert!(!store.verify_password("alice", eight));
        assert!(store.verify_password("alice", "new p\u{e4}ssword with space"));

        // A failed replacement keeps the previous password.
        assert!(matches!(
            store.set_password("alice", "short"),
            Err(SecureError::InvalidPassword)
        ));
        assert!(store.verify_password("alice", "new p\u{e4}ssword with space"));

        // Removal frees capacity.
        assert!(store.remove("bob"));
        assert!(!store.remove("bob"));
        assert!(!store.remove("never-existed"));
        assert_eq!(store.len(), 1);
        store
            .set_password("carol", "carol's long password")
            .expect("room after removal");
        assert_eq!(store.len(), 2);

        // Zero-capacity store accepts nobody.
        let mut zero = PasswordStore::with_capacity_and_policy(0, test_policy()).expect("store");
        assert!(matches!(
            zero.set_password("alice", "long enough password"),
            Err(SecureError::PasswordStoreFull { limit: 0 })
        ));
        assert!(matches!(
            zero.set_hash("alice", &test_store().hash_password("long enough").unwrap()),
            Err(SecureError::PasswordStoreFull { limit: 0 })
        ));
        assert_eq!(
            PasswordStore::with_capacity(3).expect("store").capacity(),
            3
        );
        assert_eq!(
            PasswordStore::new().expect("store").capacity(),
            DEFAULT_MAX_USERS
        );
    }

    #[test]
    fn same_password_gets_distinct_salted_hashes() {
        let store = test_store();
        let first = store.hash_password("correct horse battery").unwrap();
        let second = store.hash_password("correct horse battery").unwrap();
        assert_ne!(first, second, "random salt must differ per hash");
        assert!(first.starts_with("$argon2id$v=19$"));
        assert!(second.starts_with("$argon2id$v=19$"));
        assert!(validate_phc(&first).is_ok());
        assert!(validate_phc(&second).is_ok());

        let mut store = test_store();
        store
            .set_password("alice", "correct horse battery")
            .unwrap();
        store.set_password("bob", "correct horse battery").unwrap();
        assert!(store.verify_password("alice", "correct horse battery"));
        assert!(store.verify_password("bob", "correct horse battery"));
        // Stored hashes differ: re-setting alice with the same password would
        // otherwise be deterministic. Check through set_hash replacement of a
        // fresh hash and through two fresh hashes above.
        let alice_rehash = store.hash_password("correct horse battery").unwrap();
        assert_ne!(alice_rehash, first);
    }

    #[test]
    fn set_hash_validates_phc_and_verifies() {
        let source = test_store();
        let valid = source.hash_password("valid password 1").unwrap();
        let mut store = test_store();
        store.set_hash("alice", &valid).expect("valid PHC accepted");
        assert_eq!(store.len(), 1);
        assert!(store.verify_password("alice", "valid password 1"));
        assert!(!store.verify_password("alice", "valid password 2"));

        // Hashes generated with different (accepted) parameters still verify.
        let other_params = PasswordStore::with_policy(PasswordPolicy {
            hasher: PasswordHasherConfig::new(64, 2, 2),
            ..test_policy()
        })
        .unwrap();
        let other_hash = other_params.hash_password("other params password").unwrap();
        store
            .set_hash("bob", &other_hash)
            .expect("accepted within bounds");
        assert!(store.verify_password("bob", "other params password"));

        // A malformed hash never replaces an existing entry.
        let before_bad = [
            String::new(),
            "not a phc string".to_owned(),
            "$argon2id$v=19$m=8,t=1,p=1$c2FsdHNhbHQ".to_owned(),
            "$argon2id$v=19$m=8,t=1,p=1$c2FsdHNhbHQ$".to_owned(),
            "$argon2id$v=19$m=8,t=1,p=1$c2FsdHNhbHQ$AAAA".to_owned(),
            valid.replace("argon2id", "argon2i"),
            valid.replace("v=19", "v=16"),
            valid.replace("m=8", "m=7"),
            valid.replace("m=8", "m=999999999"),
            valid.replace("m=8,t=1,p=1", "t=1,p=1"),
            format!("{valid}$extra"),
            format!("{valid}x"),
            format!("${}", "a".repeat(600)),
        ];
        for bad in &before_bad {
            assert!(
                matches!(
                    store.set_hash("alice", bad),
                    Err(SecureError::InvalidPasswordHash(_))
                ),
                "hash {bad:?} must be rejected"
            );
            assert_eq!(store.len(), 2);
            assert!(store.verify_password("alice", "valid password 1"));
        }
        // Validation errors never echo the PHC string.
        let error = store
            .set_hash("alice", &valid.replace("argon2id", "argon2i"))
            .unwrap_err();
        let text = error.to_string();
        assert!(!text.contains("argon2i$"), "error leaked hash: {text}");
        assert!(text.contains("invalid password hash"));

        // Invalid usernames and full stores are still enforced.
        assert!(matches!(
            store.set_hash("bad name", &valid),
            Err(SecureError::InvalidUsername)
        ));
        let mut full = PasswordStore::with_capacity_and_policy(1, test_policy()).unwrap();
        full.set_hash("alice", &valid).unwrap();
        assert!(matches!(
            full.set_hash("bob", &valid),
            Err(SecureError::PasswordStoreFull { limit: 1 })
        ));
        // Replacing at capacity works.
        let valid2 = source.hash_password("valid password 2").unwrap();
        full.set_hash("alice", &valid2).unwrap();
        assert!(full.verify_password("alice", "valid password 2"));
        assert!(!full.verify_password("alice", "valid password 1"));
        assert!(full.remove("alice"));
        assert!(full.is_empty());
    }

    #[test]
    fn unknown_users_and_wrong_lengths_still_do_argon2_work() {
        let mut store = test_store();
        store.set_password("alice", "correct horse").unwrap();
        // Unknown user: one dummy verification, always false.
        assert!(!store.verify_password("mallory", "correct horse"));
        assert!(!store.verify_password("mallory", ""));
        // Known user with out-of-policy lengths: verified then rejected.
        assert!(!store.verify_password("alice", "short"));
        assert!(!store.verify_password("alice", &"x".repeat(129)));
        // Known user with the right password inside policy.
        assert!(store.verify_password("alice", "correct horse"));
        // Verify through the byte interface as used by the protocol.
        assert!(store.verify_password_bytes("alice", b"correct horse"));
        assert!(!store.verify_password_bytes("mallory", b"correct horse"));
        assert!(!store.verify_password_bytes("alice", b"short"));
    }

    #[test]
    fn debug_output_redacts_passwords_hashes_and_stored_usernames() {
        let mut store = test_store();
        store
            .set_password("alice", "correct horse battery")
            .unwrap();
        let hash = store.hash_password("correct horse battery").unwrap();
        let text = format!("{store:?}");
        assert!(text.contains("PasswordStore"));
        assert!(text.contains("len: 1"));
        assert!(!text.contains("alice"));
        assert!(!text.contains("correct horse"));
        assert!(!text.contains("$argon2"));
        assert!(!text.contains(&hash));

        let creds = PasswordCredentials::new("alice", "correct horse battery").unwrap();
        assert_eq!(creds.username(), "alice");
        assert_eq!(creds.password(), b"correct horse battery");
        let text = format!("{creds:?}");
        assert!(text.contains("alice"));
        assert!(text.contains("<redacted>"));
        assert!(!text.contains("correct horse"));
        assert!(!text.contains("battery"));

        // `PasswordHasherConfig` / policy Debug contain only parameters.
        let policy_text = format!("{:?}", PasswordPolicy::default());
        assert!(policy_text.contains("19456"));
        assert!(!policy_text.contains("correct horse"));
    }

    #[test]
    fn credentials_validate_username_and_hard_password_bounds() {
        let creds = PasswordCredentials::new("alice", "x").expect("non-empty password accepted");
        assert_eq!(creds.username(), "alice");
        assert_eq!(creds.password(), b"x");
        let max = "y".repeat(MAX_PASSWORD_BYTES);
        let creds = PasswordCredentials::new("alice", &max).expect("128-byte password accepted");
        assert_eq!(creds.password().len(), 128);
        let unicode = PasswordCredentials::new("alice", "p\u{e4}ss word \u{5bc6}\u{7801}").unwrap();
        assert_eq!(
            unicode.password(),
            "p\u{e4}ss word \u{5bc6}\u{7801}".as_bytes()
        );

        for bad_user in [
            "",
            "bad name",
            "bad\nname",
            "caf\u{e9}",
            "x".repeat(65).as_str(),
        ] {
            assert!(matches!(
                PasswordCredentials::new(bad_user, "long enough"),
                Err(SecureError::InvalidUsername)
            ));
        }
        for bad_password in ["", "z".repeat(129).as_str()] {
            assert!(matches!(
                PasswordCredentials::new("alice", bad_password),
                Err(SecureError::InvalidPassword)
            ));
        }
    }

    #[test]
    fn hash_password_enforces_policy() {
        let store = test_store();
        assert!(matches!(
            store.hash_password("short"),
            Err(SecureError::InvalidPassword)
        ));
        assert!(matches!(
            store.hash_password(""),
            Err(SecureError::InvalidPassword)
        ));
        assert!(matches!(
            store.hash_password(&"x".repeat(129)),
            Err(SecureError::InvalidPassword)
        ));
        assert!(store.hash_password("12345678").is_ok());
    }
}
