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

mod store;
mod types;

pub use self::store::{PasswordCredentials, PasswordStore};
use self::types::*;
pub use self::types::{
    PasswordHasherConfig, PasswordPolicy, DEFAULT_ARGON2_M_COST_KIB, DEFAULT_ARGON2_P_COST,
    DEFAULT_ARGON2_T_COST, DEFAULT_PASSWORD_MAX_BYTES, DEFAULT_PASSWORD_MIN_BYTES,
    MAX_PASSWORD_BYTES,
};

#[cfg(test)]
mod tests;
