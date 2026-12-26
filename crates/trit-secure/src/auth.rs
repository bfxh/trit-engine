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

mod frame;
mod handshake;
mod mac;
mod psk_store;
mod server_auth;

use self::frame::*;
#[cfg(test)]
pub(crate) use self::frame::{decode_auth_frame, encode_auth_frame};
pub(crate) use self::frame::{read_auth_frame, write_auth_frame, AuthFrame};
pub use self::frame::{
    AUTH_SECRET_LEN, DEFAULT_MAX_USERS, MAX_AUTH_FRAME_BYTES, MAX_PSK_KEYS_PER_USER,
    MAX_USERNAME_LEN, MIN_AUTH_FRAME_BYTES,
};
#[cfg(test)]
use self::handshake::*;
pub(crate) use self::handshake::{
    authenticate_client_password, authenticate_client_psk, authenticate_server,
};
use self::mac::*;
pub(crate) use self::mac::{client_mac, server_mac};
pub use self::psk_store::{AuthStore, PskKeyId, PskKeyInfo};
pub(crate) use self::server_auth::AuthMethod;
pub use self::server_auth::{validate_username, AuthCredentials, ServerAuth};

#[cfg(test)]
mod tests;
