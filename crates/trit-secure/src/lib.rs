//! **L3 · secure** — blocking rustls transport with optional mutual TLS and
//! PSK or Argon2id-password authentication plus authentication rate limiting
//! for `trit_link::Message` traffic.
//!
//! This crate wraps [`trit_link::Message`] traffic in a real TLS session and
//! adds an application-level authentication exchange selected by the client:
//! a pre-shared-key (PSK) HMAC-SHA256 challenge-response, or password
//! verification against Argon2id PHC hashes. It does not implement TLS, cipher
//! suites, or cryptographic primitives itself: transport security is delegated
//! to `rustls` (with the `ring` provider and TLS 1.2/1.3 safe defaults),
//! authentication uses `hmac`/`sha2` (HMAC-SHA256), `argon2` (Argon2id v19),
//! and `ring::rand::SystemRandom` for nonces, and `zeroize` for password
//! buffers.
//!
//! # Security model
//!
//! * **TLS (rustls)** provides transport confidentiality, integrity, and
//!   *server* authentication. [`SecureConnector`] trusts only the PEM root
//!   certificates passed to it, verifies the server certificate chain, and
//!   verifies the server name (`server_name` against DNS/IP subject
//!   alternative names). Certificate and name verification are always
//!   enabled; there is no API to install a custom verifier, disable
//!   verification, or fall back to plaintext. A failed TLS handshake never
//!   yields a connection. This is unchanged when a client identity is
//!   configured for mutual TLS.
//! * **Mutual TLS (optional, server-enforced).** Listeners built with
//!   [`SecureServer::bind_mtls`], [`SecureServer::bind_mtls_with_config`],
//!   [`SecureServer::bind_password_mtls`],
//!   [`SecureServer::bind_password_mtls_with_config`], or
//!   [`SecureServer::bind_mtls_with_auth`] require a client certificate chain
//!   verified by rustls' `WebPkiClientVerifier` against exactly the supplied
//!   client root CA certificates. Missing client certificates, certificates
//!   from another CA, and untrusted self-signed leaves fail the handshake.
//!   There is no optional or skip-verification mode. Plain `bind*` entry
//!   points keep using `with_no_client_auth` and ignore client certificates.
//!   [`SecureConnection::peer_cert_sha256`] exposes the verified peer leaf
//!   certificate's SHA-256 digest and [`SecureConnection::has_peer_certificate`]
//!   reports its presence. Authentication runs only after TLS (and mTLS when
//!   configured) succeeds.
//! * **PSK challenge-response (method `1`, multi-version key ids).** Each
//!   username maps to one or more 32-byte pre-shared secrets identified by
//!   store-wide, never-reused [`PskKeyId`]s in a bounded [`AuthStore`]. A user
//!   has one current key plus previous keys kept for a grace period (at most
//!   [`MAX_PSK_KEYS_PER_USER`] keys by default, configurable through
//!   [`AuthStore::with_capacity_and_max_keys`]). [`AuthStore::rotate_psk`]
//!   adds a new current key and keeps the old one valid until
//!   [`AuthStore::retire_psk`] or user removal; rotating past the limit is an
//!   explicit [`SecureError::PskKeyLimitExceeded`] error that preserves all
//!   existing keys, and the current key can never be retired.
//!   [`AuthStore::psk_keys`] lists key ids and the current flag without
//!   exposing secrets. Stored key material is kept in zeroizing memory. The
//!   client proves knowledge of the secret first and the server proves
//!   knowledge of the same secret before the client returns a connection. The
//!   secret must be a high-entropy key generated and distributed out of band.
//!   [`AuthCredentials::new`] requests the server's current key (key id `0`);
//!   [`AuthCredentials::new_with_key_id`] pins a specific key id (for example
//!   a previous key during rotation). Old keys are valid for new connections
//!   until retired/removed; established connections are never affected by
//!   rotation.
//! * **Password authentication (method `2`).** A bounded [`PasswordStore`]
//!   maps validated usernames to Argon2id version 19 PHC strings with random
//!   salts (production default `m = 19456 KiB`, `t = 2`, `p = 1`; lower-cost
//!   [`PasswordHasherConfig`] values exist for tests only). Passwords are
//!   `8..=128` bytes by default ([`PasswordPolicy`]), may contain Unicode and
//!   spaces, and are sent only inside the established TLS session after a
//!   fresh server `Challenge`. Unknown users and out-of-policy lengths still
//!   perform one dummy Argon2id verification so failures are uniform in work
//!   and in response. [`PasswordCredentials`] keeps the password in zeroizing
//!   memory, is not `Clone`, and redacts it from `Debug`; password frames are
//!   encoded in zeroizing buffers; passwords never appear in logs or errors.
//!   [`SecureServer::set_password`] and [`SecureServer::remove_password`] hot
//!   update password credentials for future accepts.
//! * **Authentication protocol (version 3).** Authentication frames use their
//!   own strict two-byte little-endian length prefix followed by `kind: u8`,
//!   `version: u8` (always `3`), and a kind-specific payload. Total frame
//!   size is capped by [`SecureConfig::max_auth_frame_bytes`] (default and
//!   hard maximum [`MAX_AUTH_FRAME_BYTES`] = 512; minimum
//!   [`MIN_AUTH_FRAME_BYTES`] = 106). `AuthHello` carries a method byte and a
//!   `u32` little-endian PSK key-id selector (`0` = server current key), so
//!   PSK and password clients are distinguishable and key versions are
//!   negotiated; the server dispatches on the method and never falls back to
//!   another store. Declared lengths are checked before allocation;
//!   truncation, trailing bytes, unsupported versions (including old version
//!   1 and version 2 frames), unknown or mismatched methods, unknown kinds,
//!   unexpected frames, invalid usernames/password fields, non-zero `key_id`
//!   on a password Hello, and all-zero nonces are rejected without panicking.
//!
//! | step | direction | frame | payload (version 3) |
//! |------|-----------|-------|---------------------|
//! | 1 | client → server | `AuthHello` (`kind=1`) | `method: u8` (`1` PSK, `2` password), `name_len: u8`, `name`, `client_nonce[32]`, `key_id: u32 LE` (`0` = current) |
//! | 2 | server → client | `Challenge` (`kind=2`) | `key_id: u32 LE` (resolved PSK key id, `0` for password), `server_nonce[32]` |
//! | 3a | client → server | `Response` (`kind=3`, PSK) | `mac[32]` |
//! | 3b | client → server | `PasswordResponse` (`kind=6`, password) | password bytes (1..=128, UTF-8) |
//! | 4a | server → client | `Accept` (`kind=4`, PSK) | `server_mac[32]` |
//! | 4b | server → client | `PasswordAccept` (`kind=7`, password) | `status=1`, `server_nonce[32]` echo |
//! | 4c | server → client | `AuthReject` (`kind=5`) | generic reason `1` |
//!
//! The server resolves the client's key selector against the user's keys: `0`
//! selects the current key, a non-zero value selects exactly that current or
//! previous key. The resolved key id is echoed in `Challenge`; the client
//! accepts any non-zero id when it asked for `0` (and uses it for its MAC) and
//! requires an exact echo when it asked for a specific id. PSK MAC inputs bind
//! the method, resolved key id, name, and both nonces:
//!
//! ```text
//! context    = method (u8) || key_id (u32 LE) || name_len (u16 LE) || name
//!              || client_nonce[32] || server_nonce[32]
//! client mac = HMAC-SHA256(secret, b"TRIT-AUTH-V3"        || context)
//! server mac = HMAC-SHA256(secret, b"TRIT-AUTH-ACCEPT-V3" || context)
//! ```
//!
//! Both nonces are 32 fresh bytes from `ring::rand::SystemRandom` on every
//! connection and all-zero nonces are rejected. Together with TLS this makes
//! recorded exchanges non-replayable. The PSK server checks the client MAC
//! with `hmac`'s constant-time `verify_slice`. Password authentication relies
//! on the TLS-authenticated server plus Argon2id verification; the
//! `PasswordAccept` frame carries no reusable secret and is accepted by the
//! client only when its echoed `server_nonce` matches the challenge of the
//! same connection. The client never sends the password before receiving a
//! `Challenge` after the verified TLS handshake.
//!
//! **Uniform failure.** The server sends a `Challenge` for every syntactically
//! valid `AuthHello` with an enabled method, whether or not the username
//! exists; it performs the same class of verification work for unknown users,
//! unknown or retired key ids, and wrong secrets (dummy HMAC key with a
//! plausible resolved key id echoed) or wrong passwords (dummy Argon2id hash)
//! and on any credential failure sends the same fixed `AuthReject` frame and
//! returns [`SecureError::AuthFailed`]. The client maps `AuthReject`, a
//! missing/invalid server MAC, a mismatched resolved key id, a mismatched
//! password-accept echo, and other rejections to [`SecureError::AuthFailed`].
//! An unsupported method is answered with `AuthReject` before any `Challenge`
//! and reported server-side as [`AuthError::MethodMismatch`]. Frame/protocol
//! violations fail with dedicated [`SecureError::Auth`] / [`SecureError::Io`]
//! errors and still never produce a connection.
//!
//! * **Rate limiting.** [`SecureServer`] applies the [`RateLimiter`]
//!   configured in [`SecureConfig::rate_limit`]. It checks the peer IP right
//!   after `accept` and before any TLS work, and checks IP + username after
//!   `AuthHello` and before any `Challenge`, HMAC, or Argon2id work; locked
//!   peers are dropped with [`SecureError::RateLimited`] while the listener
//!   stays usable. Failures are counted per IP and per username inside a fixed
//!   window with exponential lockouts (`base_backoff` doubling up to
//!   `max_backoff`), bounded by `max_entries` buckets with deterministic
//!   eviction, and conservative handling of clock rollback. Successful
//!   authentication clears both buckets. See [`RateLimiter`] for the exact
//!   counting, backoff, eviction, and clock-rollback semantics.
//!
//! # Connections and messages
//!
//! A [`SecureConnection`] is obtained only from [`SecureConnector::connect`] /
//! [`SecureConnector::connect_password`] / [`SecureConnector::connect_with`]
//! (client, after TLS verification, the server's confirmation) or
//! [`SecureServer::accept`] (server, after TLS and a valid authentication
//! response). [`SecureConnection::peer_identity`] returns the authenticated
//! username, [`SecureConnection::peer_cert_sha256`] the verified peer leaf
//! certificate digest if any. [`SecureConnection::send_message`] bounds the
//! frame with [`trit_link::encode`] and `SecureConfig::limits`, writes it
//! completely with [`trit_link::write_frame`] through rustls, and flushes.
//! [`SecureConnection::recv_message`] reads one frame with
//! [`trit_link::read_frame`] and the configured [`trit_link::Limits`],
//! returning `Ok(None)` on a clean TLS shutdown at a frame boundary. Dropping
//! the connection performs a best-effort TLS `close_notify`.
//!
//! Server `accept` failures are per-connection: bad TLS bytes, failed
//! handshakes, missing/untrusted client certificates, timeouts, rate-limit
//! rejections, and failed authentication all return an error while leaving the
//! listener usable for later connections.
//!
//! # Server configuration and hot updates
//!
//! [`SecureServer`] keeps its authentication stores ([`ServerAuth`]:
//! `Psk`, `Password`, or `PskOrPassword`), TLS state, and [`SecureConfig`]
//! behind interior mutability (`RwLock` / `Mutex`). `accept(&self)` snapshots
//! them per connection, and [`SecureServer::replace_auth`] /
//! [`SecureServer::update_config`] hot-swap them for future accepts.
//!
//! Online rotation APIs take `&SecureServer` and atomically install a new
//! snapshot for future accepts, while in-flight handshakes keep the snapshot
//! they started with and established [`SecureConnection`]s are never
//! disturbed:
//!
//! * **PSK keys:** [`SecureServer::rotate_psk`] adds a new current key and
//!   keeps the previous key valid for a grace period,
//!   [`SecureServer::retire_psk`] removes a previous key (the current key can
//!   never be retired), and [`SecureServer::psk_keys`] lists key ids/current
//!   flags. They work for both `Psk` and `PskOrPassword` configurations and
//!   return [`SecureError::NoPskStore`] when no PSK store exists. In-flight
//!   handshakes use the auth snapshot captured when they were accepted.
//! * **Passwords:** [`SecureServer::set_password`] and
//!   [`SecureServer::remove_password`] update/remove password entries for both
//!   `Password` and `PskOrPassword` configurations and return
//!   [`SecureError::NoPasswordStore`] when no password store exists. The
//!   Argon2id hash for a new password is computed before the auth write lock
//!   is taken, so hashing does not block concurrent accepts or rotations.
//! * **TLS:** [`SecureServer::rotate_tls_identity`] rebuilds the rustls
//!   server configuration with the same validation as `bind*`, preserving
//!   mandatory client certificate verification and the client root store on
//!   mTLS listeners; bad PEM or a key/certificate mismatch leaves the old
//!   config serving. [`SecureServer::rotate_client_roots`] replaces the
//!   client trust anchors of an mTLS listener while preserving the server
//!   identity (non-mTLS listeners return [`SecureError::NotMtlsServer`]).
//!   Established connections keep using their old TLS session.
//!
//! # Not implemented (and not pretended)
//!
//! * No async runtime, tokio integration, background threads, or internal
//!   accept loop; the caller blocks on `accept`/`connect` and may use threads.
//! * No automatic rotation scheduling, no CRL/OCSP revocation checking, no
//!   certificate pinning beyond the supplied roots, no distributed/shared
//!   rate limiting (state is per-process), no account lockout persistence
//!   across restarts, and no TLS key logging or custom resumption/ALPN/
//!   cipher-suite knobs.
//! * No claim that zeroization of in-memory key material can erase copies made
//!   by the OS, allocator, or rustls internals; PSK keys and credential
//!   buffers are held in `zeroize::Zeroizing` and wiped on retirement/removal
//!   /drop on a best-effort basis. No plaintext mode, no "accept any
//!   certificate" escape hatch, no optional client certificates, and no
//!   protocol downgrade.
//!
//! # Example
//!
//! ```
//! use std::time::Duration;
//! use trit_secure::{
//!     AuthCredentials, AuthStore, SecureConnector, SecureServer, ServerIdentity,
//! };
//!
//! # fn demo(
//! #     cert_pem: &str,
//! #     key_pem: &str,
//! #     root_pem: &str,
//! #     secret: [u8; 32],
//! # ) -> Result<(), trit_secure::SecureError> {
//! let mut users = AuthStore::new();
//! users.insert("alice", secret)?;
//! let identity = ServerIdentity::from_pem(cert_pem, key_pem)?;
//! let server = SecureServer::bind("127.0.0.1:0", identity, users)?;
//! let addr = server.local_addr()?;
//!
//! // On the server thread: let mut connection = server.accept()?;
//! let connector = SecureConnector::new(root_pem)?;
//! let creds = AuthCredentials::new("alice", secret)?;
//! let connection =
//!     connector.connect(addr, "localhost", &creds, Duration::from_secs(2))?;
//! assert_eq!(connection.peer_identity(), "alice");
//! assert!(connection.has_peer_certificate());
//! # Ok(())
//! # }
//! # let _ = demo;
//! ```

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod auth;
mod error;
mod password;
mod rate_limit;
mod transport;

pub use auth::{
    validate_username, AuthCredentials, AuthStore, PskKeyId, PskKeyInfo, ServerAuth,
    AUTH_SECRET_LEN, DEFAULT_MAX_USERS, MAX_AUTH_FRAME_BYTES, MAX_PSK_KEYS_PER_USER,
    MAX_USERNAME_LEN, MIN_AUTH_FRAME_BYTES,
};
pub use error::{AuthError, SecureError};
pub use password::{
    PasswordCredentials, PasswordHasherConfig, PasswordPolicy, PasswordStore,
    DEFAULT_ARGON2_M_COST_KIB, DEFAULT_ARGON2_P_COST, DEFAULT_ARGON2_T_COST,
    DEFAULT_PASSWORD_MAX_BYTES, DEFAULT_PASSWORD_MIN_BYTES, MAX_PASSWORD_BYTES,
};
pub use rate_limit::{
    RateLimitConfig, RateLimited, RateLimiter, DEFAULT_BASE_BACKOFF, DEFAULT_MAX_BACKOFF,
    DEFAULT_MAX_ENTRIES, DEFAULT_MAX_FAILURES, DEFAULT_WINDOW, MAX_ENTRIES_LIMIT,
    MAX_FAILURES_LIMIT, MAX_RATE_LIMIT_DURATION,
};
pub use transport::{
    ClientCredentials, ClientIdentity, SecureConfig, SecureConnection, SecureConnector,
    SecureServer, ServerIdentity, DEFAULT_HANDSHAKE_TIMEOUT, DEFAULT_IO_TIMEOUT,
};
