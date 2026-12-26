//! Hashing helpers, PHC validation, `PasswordStore` and `PasswordCredentials`.
//!
//! Split out of `password.rs` in round 107; same code, own module.

use super::*;

pub(super) fn invalid_hash(reason: &'static str) -> SecureError {
    SecureError::InvalidPasswordHash(reason.to_owned())
}

pub(super) fn hash_with(argon2: &Argon2<'_>, password: &[u8]) -> Result<String, SecureError> {
    let hash = argon2
        .hash_password(password)
        .map_err(|error| SecureError::Crypto(format!("password hashing failed: {error}")))?;
    Ok(hash.to_string())
}

pub(super) fn verify_with(argon2: &Argon2<'_>, password: &[u8], phc_hash: &str) -> bool {
    match PasswordHash::new(phc_hash) {
        Ok(parsed) => argon2.verify_password(password, &parsed).is_ok(),
        Err(_) => false,
    }
}

pub(super) fn make_dummy_hash(argon2: &Argon2<'_>) -> Result<String, SecureError> {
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
pub(super) fn validate_phc(phc_hash: &str) -> Result<(), SecureError> {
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
    pub(super) entries: BTreeMap<String, String>,
    pub(super) capacity: usize,
    pub(super) policy: PasswordPolicy,
    pub(super) dummy_hash: String,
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
    pub(super) username: String,
    pub(super) password: Zeroizing<Vec<u8>>,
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
