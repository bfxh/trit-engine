//! Blocking rustls transport: TLS materials, server and connector, and the
//! authenticated connection that carries bounded `trit-link` frames.
//!
//! Both sides are strictly blocking and single-threaded per connection:
//! callers run a server accept loop or a client connect on whichever thread
//! they own. No async runtime, background thread, or global rustls provider
//! installation is involved; every rustls configuration is built explicitly
//! from the `ring` provider with safe default protocol versions (TLS 1.2 and
//! TLS 1.3).
//!
//! Security properties and limits:
//!
//! * The connector trusts only the PEM root certificates passed to it
//!   ([`SecureConnector::new`], [`SecureConnector::new_with_config`],
//!   [`SecureConnector::with_client_identity`],
//!   [`SecureConnector::with_client_identity_and_config`]). Chain
//!   verification and DNS/IP name verification are performed by rustls
//!   (`WebPkiServerVerifier`); this crate never installs a custom or
//!   "dangerous" certificate verifier and offers no switch to skip
//!   verification, no plaintext fallback, and no protocol downgrade.
//! * The server presents one certificate chain and key per listener
//!   ([`ServerIdentity`]). Plain listeners use `with_no_client_auth` and do
//!   not request client certificates. Mutual-TLS listeners are created only
//!   through the explicit `*_mtls*` entry points, which build a mandatory
//!   `WebPkiClientVerifier` from the supplied client root CA certificates and
//!   install it with `with_client_cert_verifier`; clients that present no
//!   certificate, a certificate from another CA, or a self-signed leaf that is
//!   not a trusted CA fail the TLS handshake before any application
//!   authentication runs. There is no optional or skip-verification mode.
//! * Clients present a client certificate chain and key only when built with
//!   [`ClientIdentity`] / [`SecureConnector::with_client_identity`]; such a
//!   connector still verifies the server certificate and hostname exactly like
//!   the default connector. A connector without a client identity behaves as
//!   before and simply presents no certificate.
//! * After the TLS handshake the server (for mTLS listeners) requires that
//!   rustls recorded a verified peer certificate; both sides then run the
//!   application authentication selected by the client (HMAC-SHA256 PSK or
//!   Argon2id password; see [`crate::ClientCredentials`] and
//!   [`crate::ServerAuth`]). No `trit-link` message is read or written until
//!   both TLS and application authentication succeed.
//! * [`SecureConnection::peer_cert_sha256`] returns the lowercase hex SHA-256
//!   of the peer's leaf certificate DER (the client certificate on an mTLS
//!   server connection, the server certificate on a client connection) and
//!   [`SecureConnection::has_peer_certificate`] reports whether such a
//!   verified certificate exists. A plain non-mTLS server connection has no
//!   peer certificate.
//! * A TLS handshake or authentication failure never yields a
//!   [`SecureConnection`]. Failures on the server side are per-connection
//!   errors from [`SecureServer::accept`]; the listener remains usable.
//! * During handshake and authentication a per-connection deadline
//!   (`handshake_timeout` on the server; `min(timeout, handshake_timeout)` on
//!   the client) bounds every socket read and write. After authentication the
//!   socket read/write timeouts are set to `io_timeout`.
//! * Once established, `send_message` / `recv_message` frame `trit_link`
//!   messages inside TLS using `trit_link::encode`, `trit_link::write_frame`
//!   and `trit_link::read_frame` with the configured [`trit_link::Limits`];
//!   outbound frames above `limits.max_frame_bytes` are refused before
//!   writing.
//!
//! # Authentication and rate limiting on the server
//!
//! [`SecureServer`] snapshots its authentication stores ([`ServerAuth`]:
//! PSK-only, password-only, or either), TLS configuration, and
//! [`SecureConfig`] under interior mutability for every `accept` call, so
//! [`SecureServer::replace_auth`] and [`SecureServer::update_config`] can hot
//! swap credentials or settings for future connections without blocking
//! in-flight handshakes.
//!
//! Online credential rotation works on `&SecureServer` and installs a new
//! snapshot atomically for future accepts; handshakes already in flight keep
//! the snapshot they started with, and established [`SecureConnection`]s hold
//! no credential or TLS configuration state and are never disturbed:
//!
//! * [`SecureServer::rotate_psk`] / [`SecureServer::retire_psk`] /
//!   [`SecureServer::psk_keys`] update, retire, or inspect PSK keys of the
//!   active PSK store (both `Psk` and `PskOrPassword` configurations) while
//!   leaving password users untouched.
//! * [`SecureServer::set_password`] / [`SecureServer::remove_password`]
//!   update or remove password entries (both `Password` and `PskOrPassword`
//!   configurations) while leaving PSK users untouched. The Argon2id hash of
//!   a new password is computed before taking the server's auth lock, so
//!   expensive hashing never blocks concurrent accepts or rotations; only the
//!   short copy-on-write snapshot swap is serialized.
//! * [`SecureServer::rotate_tls_identity`] rebuilds the rustls
//!   [`ServerConfig`] from a new [`ServerIdentity`] using the same validation
//!   as the `bind*` constructors while preserving whether client certificates
//!   are required and the parsed client root store of an mTLS listener. The
//!   new config replaces the active one only after rustls accepted the
//!   certificate/key pair, so a bad PEM or mismatched key leaves the old
//!   config serving. [`SecureServer::rotate_client_roots`] replaces the
//!   mandatory client trust anchors of an mTLS listener while keeping the
//!   current server identity; it is rejected on non-mTLS listeners.
//!
//! Before any TLS work, `accept` checks the peer IP against the server's
//! [`crate::RateLimiter`] (`SecureConfig::rate_limit`); a locked peer is
//! dropped immediately with [`SecureError::RateLimited`] and the listener
//! stays usable. After a valid `AuthHello` names the user, the limiter is
//! checked again for the IP and username before a `Challenge` is sent or any
//! HMAC/Argon2id verification runs. TLS handshake failures and authentication
//! failures are recorded as failures against the peer IP (and username once
//! known); successful authentication clears both buckets. See
//! [`crate::RateLimiter`] for the exact counting, backoff, eviction, and
//! clock-rollback semantics.

use std::fmt;
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::server::WebPkiClientVerifier;
use rustls::{
    ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection, StreamOwned,
};
use sha2::{Digest, Sha256};
use trit_link::{Limits, Message, WireError};
use zeroize::Zeroizing;

use crate::auth::{
    self, validate_username, AuthCredentials, AuthStore, PskKeyId, PskKeyInfo, ServerAuth,
    AUTH_SECRET_LEN,
};
use crate::error::{classify_io, SecureError};
use crate::password::{PasswordCredentials, PasswordStore};
use crate::rate_limit::{RateLimitConfig, RateLimiter};

mod config;
mod connection;
mod connector;
mod identity;
mod server_accept;
mod server_bind;
mod server_rotate;
mod tls;

pub use self::config::{SecureConfig, DEFAULT_HANDSHAKE_TIMEOUT, DEFAULT_IO_TIMEOUT};
pub use self::connection::SecureConnection;
use self::connection::*;
pub use self::connector::{ClientCredentials, SecureConnector};
use self::identity::*;
pub use self::identity::{ClientIdentity, ServerIdentity};
use self::tls::*;

struct TlsServerState {
    config: Arc<ServerConfig>,
    require_client_cert: bool,
    /// Active server identity retained so mTLS client roots can be rotated
    /// without changing the certificate/key pair.
    identity: ServerIdentity,
    /// Parsed client trust anchors of an mTLS listener (`None` on plain
    /// listeners). Retained so the server identity can be rotated without
    /// losing mandatory client certificate verification.
    client_roots: Option<Arc<RootCertStore>>,
}

/// Blocking TLS server listener with PSK and/or password authentication, optional
/// mandatory mutual TLS, and built-in authentication rate limiting.
///
/// Holds a bound `TcpListener`, one rustls [`ServerConfig`] (single
/// certificate chain; a mandatory client certificate verifier for mTLS
/// listeners), the enabled [`ServerAuth`] stores, the [`RateLimiter`], and the
/// [`SecureConfig`]. Nothing runs in the background: call
/// [`SecureServer::accept`] from the thread that should serve the next
/// connection.
///
/// Authentication stores, TLS state, and configuration live behind interior
/// mutability (`RwLock` / `Mutex`): [`SecureServer::replace_auth`],
/// [`SecureServer::update_config`], [`SecureServer::rotate_psk`],
/// [`SecureServer::retire_psk`], [`SecureServer::set_password`],
/// [`SecureServer::remove_password`], [`SecureServer::rotate_tls_identity`],
/// and [`SecureServer::rotate_client_roots`] take `&self` and atomically
/// affect future accepts while in-flight handshakes finish with the snapshot
/// they started with and established connections are untouched.
/// `accept(&self)` remains callable through a shared reference and the server
/// is `Send + Sync`.
pub struct SecureServer {
    listener: TcpListener,
    tls: RwLock<TlsServerState>,
    auth: RwLock<ServerAuth>,
    limiter: Mutex<RateLimiter>,
    config: RwLock<SecureConfig>,
}

impl fmt::Debug for SecureServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let require_client_cert = self
            .tls
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .require_client_cert;
        let auth = self.auth_snapshot();
        let config = self.config_snapshot();
        let rate_limit = self.lock_limiter().config().clone();
        f.debug_struct("SecureServer")
            .field("local_addr", &self.listener.local_addr().ok())
            .field("config", &config)
            .field("auth", &auth)
            .field("client_certificates", &require_client_cert)
            .field("rate_limit", &rate_limit)
            .finish_non_exhaustive()
    }
}
