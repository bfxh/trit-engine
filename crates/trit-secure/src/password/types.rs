//! Password / Argon2 constants, `PasswordHasherConfig` and `PasswordPolicy`.
//!
//! Split out of `password.rs` in round 107; same code, own module.

use super::*;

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
pub(super) const MAX_ARGON2_M_COST_KIB: u32 = 1024 * 1024;

/// Upper bound for accepted Argon2 iterations.
pub(super) const MAX_ARGON2_T_COST: u32 = 1024;

/// Upper bound for accepted Argon2 parallelism.
pub(super) const MAX_ARGON2_P_COST: u32 = 64;

/// Argon2id digest length required for stored and imported hashes.
pub(super) const PASSWORD_HASH_LEN: usize = 32;

/// Argon2 version 19 (`0x13`) as encoded in PHC strings.
pub(super) const ARGON2_VERSION_V0X13: u32 = 19;

/// Maximum accepted PHC string length handed to [`PasswordStore::set_hash`].
pub(super) const MAX_PHC_LEN: usize = 512;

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

    pub(super) fn params(&self) -> Result<Params, SecureError> {
        Params::new(self.m_cost_kib, self.t_cost, self.p_cost, None).map_err(|error| {
            SecureError::InvalidConfig(format!("invalid Argon2 parameters: {error}"))
        })
    }

    /// Build a fresh Argon2id v19 hasher. The algorithm and version are
    /// pinned; only the cost parameters come from this configuration.
    pub(super) fn argon2(&self) -> Result<Argon2<'static>, SecureError> {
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

    pub(super) fn check_password(&self, password: &str) -> Result<(), SecureError> {
        let len = password.len();
        if len < self.min_bytes || len > self.max_bytes {
            return Err(SecureError::InvalidPassword);
        }
        Ok(())
    }
}
