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

/// Default budget for one connection's TLS handshake plus authentication on
/// the server, and upper bound on the same phase for the client.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// Default socket read/write timeout of an established [`SecureConnection`].
pub const DEFAULT_IO_TIMEOUT: Duration = Duration::from_secs(5);

/// Configuration for [`SecureServer`] and [`SecureConnector`].
///
/// [`SecureConfig::default`] uses [`DEFAULT_HANDSHAKE_TIMEOUT`],
/// [`DEFAULT_IO_TIMEOUT`], [`crate::MAX_AUTH_FRAME_BYTES`],
/// [`trit_link::Limits::default`], and [`RateLimitConfig::default`].
///
/// A server holds its configuration behind interior mutability;
/// [`SecureServer::update_config`] replaces the snapshot used for future
/// `accept` calls. A connector's configuration is fixed at construction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecureConfig {
    /// Wall-clock budget for the TLS handshake plus the authentication
    /// exchange of one connection.
    ///
    /// The server bounds every `accept` handshake+auth phase by this value.
    /// The client uses `min(connect timeout, handshake_timeout)` as the budget
    /// for the TLS handshake and authentication after the TCP connection is
    /// established.
    pub handshake_timeout: Duration,
    /// Socket read and write timeout applied to every I/O operation of an
    /// established connection after TLS and authentication have completed.
    pub io_timeout: Duration,
    /// Maximum total size of one authentication frame including its two-byte
    /// length prefix. Must be in
    /// `MIN_AUTH_FRAME_BYTES..=MAX_AUTH_FRAME_BYTES` (102..=512).
    ///
    /// Password frames carry up to 128 password bytes plus 4 framing bytes,
    /// so password authentication needs `max_auth_frame_bytes >= 134`; the
    /// default 512 covers every password accepted by the default policy.
    pub max_auth_frame_bytes: usize,
    /// Decode limits for inbound `trit-link` frames and size cap for outbound
    /// `trit-link` frames carried inside TLS.
    pub limits: Limits,
    /// Authentication failure rate limiting applied by [`SecureServer::accept`]
    /// (ignored by [`SecureConnector`]). See [`RateLimitConfig`].
    pub rate_limit: RateLimitConfig,
}

impl Default for SecureConfig {
    fn default() -> Self {
        Self {
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            io_timeout: DEFAULT_IO_TIMEOUT,
            max_auth_frame_bytes: auth::MAX_AUTH_FRAME_BYTES,
            limits: Limits::default(),
            rate_limit: RateLimitConfig::default(),
        }
    }
}

impl SecureConfig {
    /// Check that timeouts are non-zero, `max_auth_frame_bytes` is within
    /// `MIN_AUTH_FRAME_BYTES..=MAX_AUTH_FRAME_BYTES`,
    /// `limits.max_frame_bytes` can hold at least a link header, and
    /// `rate_limit` is valid.
    pub fn validate(&self) -> Result<(), SecureError> {
        if self.handshake_timeout.is_zero() {
            return Err(SecureError::InvalidConfig(
                "handshake_timeout must be non-zero".to_owned(),
            ));
        }
        if self.io_timeout.is_zero() {
            return Err(SecureError::InvalidConfig(
                "io_timeout must be non-zero".to_owned(),
            ));
        }
        if Instant::now().checked_add(self.handshake_timeout).is_none()
            || Instant::now().checked_add(self.io_timeout).is_none()
        {
            return Err(SecureError::InvalidConfig(
                "timeout duration is too large".to_owned(),
            ));
        }
        if self.max_auth_frame_bytes < auth::MIN_AUTH_FRAME_BYTES
            || self.max_auth_frame_bytes > auth::MAX_AUTH_FRAME_BYTES
        {
            return Err(SecureError::InvalidConfig(format!(
                "max_auth_frame_bytes must be between {} and {}",
                auth::MIN_AUTH_FRAME_BYTES,
                auth::MAX_AUTH_FRAME_BYTES
            )));
        }
        if self.limits.max_frame_bytes < trit_link::HEADER_LEN {
            return Err(SecureError::InvalidConfig(format!(
                "limits.max_frame_bytes must be at least {}",
                trit_link::HEADER_LEN
            )));
        }
        self.rate_limit.validate()?;
        Ok(())
    }
}

/// The ring-backed rustls provider, built explicitly instead of relying on a
/// process-global default. (`ring::default_provider` carries a deprecation
/// note about post-quantum algorithms; this crate pins the ring provider on
/// purpose and does not enable any experimental or PQ features.)
#[allow(deprecated)]
fn ring_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn tls_config_error(context: &str) -> impl FnOnce(rustls::Error) -> SecureError + '_ {
    move |error| SecureError::Tls(format!("{context}: {error}"))
}

fn parse_pem_items(pem: &str) -> Result<Vec<rustls_pemfile::Item>, SecureError> {
    let mut reader = io::BufReader::new(pem.as_bytes());
    let mut items = Vec::new();
    loop {
        match rustls_pemfile::read_one(&mut reader) {
            Ok(Some(item)) => items.push(item),
            Ok(None) => return Ok(items),
            // Do not echo parser input (potentially key material) in errors.
            Err(_) => {
                return Err(SecureError::TlsMaterial(
                    "malformed PEM encoding".to_owned(),
                ));
            }
        }
    }
}

fn parse_certificates(pem: &str, what: &str) -> Result<Vec<CertificateDer<'static>>, SecureError> {
    let items = parse_pem_items(pem)?;
    let mut certs = Vec::new();
    for item in items {
        match item {
            rustls_pemfile::Item::X509Certificate(cert) => certs.push(cert),
            _ => {
                return Err(SecureError::TlsMaterial(format!(
                    "{what} PEM contains an item that is not a certificate"
                )));
            }
        }
    }
    if certs.is_empty() {
        return Err(SecureError::TlsMaterial(format!(
            "{what} PEM contains no certificates"
        )));
    }
    Ok(certs)
}

fn parse_private_key(pem: &str) -> Result<PrivateKeyDer<'static>, SecureError> {
    let items = parse_pem_items(pem)?;
    let mut key: Option<PrivateKeyDer<'static>> = None;
    for item in items {
        let candidate: PrivateKeyDer<'static> = match item {
            rustls_pemfile::Item::Pkcs1Key(inner) => inner.into(),
            rustls_pemfile::Item::Pkcs8Key(inner) => inner.into(),
            rustls_pemfile::Item::Sec1Key(inner) => inner.into(),
            _ => {
                return Err(SecureError::TlsMaterial(
                    "private key PEM contains a non-key item".to_owned(),
                ));
            }
        };
        if key.is_some() {
            return Err(SecureError::TlsMaterial(
                "private key PEM contains more than one private key".to_owned(),
            ));
        }
        key = Some(candidate);
    }
    key.ok_or_else(|| {
        SecureError::TlsMaterial("private key PEM contains no private key".to_owned())
    })
}

/// Server certificate chain and private key parsed from PEM.
///
/// Holds one or more X.509 certificates (leaf first) and exactly one private
/// key in PKCS#8, PKCS#1, or SEC1 form. The key is kept in zeroizing memory
/// and the `Debug` implementation prints only the certificate count; key bytes
/// are never formatted. Whether the key actually matches the leaf certificate
/// is checked when a [`SecureServer`] is built or when
/// [`SecureServer::rotate_tls_identity`] installs the identity.
///
/// `Clone` duplicates the parsed material (for example to retain the active
/// identity inside a server while rebuilding its TLS configuration); every
/// copy is zeroized on drop.
pub struct ServerIdentity {
    cert_chain: Vec<CertificateDer<'static>>,
    key: Zeroizing<PrivateKeyDer<'static>>,
}

impl Clone for ServerIdentity {
    fn clone(&self) -> Self {
        Self {
            cert_chain: self.cert_chain.clone(),
            key: Zeroizing::new(self.key.clone_key()),
        }
    }
}

impl ServerIdentity {
    /// Parse a PEM certificate chain and a PEM private key.
    ///
    /// `cert_chain_pem` must yield at least one `CERTIFICATE` block and no
    /// other PEM item kind; multiple certificates form the chain sent to peers
    /// (leaf first). `private_key_pem` must yield exactly one `PRIVATE KEY`
    /// (PKCS#8), `RSA PRIVATE KEY` (PKCS#1), or `EC PRIVATE KEY` (SEC1) block
    /// and no other PEM item kind. Empty input, malformed PEM, missing items,
    /// multiple private keys, or unexpected item kinds are rejected with
    /// [`SecureError::TlsMaterial`].
    pub fn from_pem(cert_chain_pem: &str, private_key_pem: &str) -> Result<Self, SecureError> {
        let cert_chain = parse_certificates(cert_chain_pem, "certificate chain")?;
        let key = parse_private_key(private_key_pem)?;
        Ok(Self {
            cert_chain,
            key: Zeroizing::new(key),
        })
    }

    /// Number of certificates in the chain.
    pub fn certificate_count(&self) -> usize {
        self.cert_chain.len()
    }
}

impl fmt::Debug for ServerIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerIdentity")
            .field("certificates", &self.cert_chain.len())
            .field("private_key", &"<redacted>")
            .finish()
    }
}

/// Client certificate chain and private key presented for mutual TLS.
///
/// Holds one or more X.509 certificates (leaf first) and exactly one private
/// key in PKCS#8, PKCS#1, or SEC1 form. The key is kept in zeroizing memory
/// and the `Debug` implementation prints only the certificate count; key bytes
/// are never formatted. Whether the key matches the leaf certificate is
/// checked when a [`SecureConnector`] is built with
/// [`SecureConnector::with_client_identity`]. An invalid client identity
/// never weakens server certificate or hostname verification.
pub struct ClientIdentity {
    cert_chain: Vec<CertificateDer<'static>>,
    key: Zeroizing<PrivateKeyDer<'static>>,
}

impl ClientIdentity {
    /// Parse a PEM client certificate chain and a PEM private key.
    ///
    /// `cert_chain_pem` must yield at least one `CERTIFICATE` block and no
    /// other PEM item kind; multiple certificates form the chain sent to the
    /// server (leaf first, followed by any intermediates). `private_key_pem`
    /// must yield exactly one `PRIVATE KEY` (PKCS#8), `RSA PRIVATE KEY`
    /// (PKCS#1), or `EC PRIVATE KEY` (SEC1) block and no other PEM item kind.
    /// Empty input, malformed PEM, missing items, multiple private keys, or
    /// unexpected item kinds are rejected with [`SecureError::TlsMaterial`].
    pub fn from_pem(cert_chain_pem: &str, private_key_pem: &str) -> Result<Self, SecureError> {
        let cert_chain = parse_certificates(cert_chain_pem, "client certificate chain")?;
        let key = parse_private_key(private_key_pem)?;
        Ok(Self {
            cert_chain,
            key: Zeroizing::new(key),
        })
    }

    /// Number of certificates in the client chain.
    pub fn certificate_count(&self) -> usize {
        self.cert_chain.len()
    }
}

impl fmt::Debug for ClientIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientIdentity")
            .field("certificates", &self.cert_chain.len())
            .field("private_key", &"<redacted>")
            .finish()
    }
}

/// Socket adapter that arms a shared deadline before every read or write.
///
/// Used only during TLS handshake and authentication. Once those complete the
/// raw `TcpStream` is extracted and given the steady-state `io_timeout`.
struct DeadlineStream {
    tcp: TcpStream,
    deadline: Instant,
}

impl DeadlineStream {
    fn new(tcp: TcpStream, deadline: Instant) -> Self {
        Self { tcp, deadline }
    }

    fn into_inner(self) -> TcpStream {
        self.tcp
    }

    fn arm(&self) -> io::Result<()> {
        let now = Instant::now();
        if now >= self.deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "TLS handshake or authentication timed out",
            ));
        }
        let remaining = self.deadline.saturating_duration_since(now);
        self.tcp.set_read_timeout(Some(remaining))?;
        self.tcp.set_write_timeout(Some(remaining))?;
        Ok(())
    }

    fn map_timeout(error: io::Error) -> io::Error {
        match error.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => io::Error::new(
                io::ErrorKind::TimedOut,
                "TLS handshake or authentication timed out",
            ),
            _ => error,
        }
    }
}

impl Read for DeadlineStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.arm()?;
        self.tcp.read(buf).map_err(Self::map_timeout)
    }
}

impl Write for DeadlineStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.arm()?;
        self.tcp.write(buf).map_err(Self::map_timeout)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.arm()?;
        self.tcp.flush().map_err(Self::map_timeout)
    }
}

fn configure_io(tcp: &TcpStream, io_timeout: Duration) -> Result<(), SecureError> {
    tcp.set_read_timeout(Some(io_timeout))?;
    tcp.set_write_timeout(Some(io_timeout))?;
    Ok(())
}

/// Lowercase hex SHA-256 of a DER-encoded certificate.
fn certificate_sha256(cert: &CertificateDer<'_>) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(cert.as_ref());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

fn build_client_root_store(pem: &str, what: &str) -> Result<RootCertStore, SecureError> {
    let certs = parse_certificates(pem, what)?;
    let mut roots = RootCertStore::empty();
    for cert in certs {
        roots
            .add(cert)
            .map_err(|_| SecureError::TlsMaterial(format!("{what} is not a valid trust anchor")))?;
    }
    if roots.is_empty() {
        return Err(SecureError::TlsMaterial(format!(
            "{what} PEM contains no usable certificates"
        )));
    }
    Ok(roots)
}

fn build_client_tls_config(
    root_cert_pem: &str,
    client_identity: Option<ClientIdentity>,
) -> Result<Arc<ClientConfig>, SecureError> {
    let roots = build_client_root_store(root_cert_pem, "root certificate")?;
    let builder = ClientConfig::builder_with_provider(ring_provider())
        .with_safe_default_protocol_versions()
        .map_err(tls_config_error("TLS client configuration failed"))?
        .with_root_certificates(roots);
    let tls_config = match client_identity {
        None => builder.with_no_client_auth(),
        Some(identity) => builder
            .with_client_auth_cert(identity.cert_chain.clone(), identity.key.clone_key())
            .map_err(|error| {
                SecureError::TlsMaterial(format!("client certificate/key rejected: {error}"))
            })?,
    };
    Ok(Arc::new(tls_config))
}

fn build_server_tls_config(
    identity: &ServerIdentity,
    client_roots: Option<&RootCertStore>,
) -> Result<(Arc<ServerConfig>, bool), SecureError> {
    let builder = ServerConfig::builder_with_provider(ring_provider())
        .with_safe_default_protocol_versions()
        .map_err(tls_config_error("TLS server configuration failed"))?;
    let (builder, require_client_cert) = match client_roots {
        None => (builder.with_no_client_auth(), false),
        Some(roots) => {
            // Mandatory client certificate verification: the builder's default
            // anonymous policy denies clients without a certificate.
            let verifier = WebPkiClientVerifier::builder_with_provider(
                Arc::new(roots.clone()),
                ring_provider(),
            )
            .build()
            .map_err(|error| {
                SecureError::TlsMaterial(format!("client root certificates rejected: {error}"))
            })?;
            (builder.with_client_cert_verifier(verifier), true)
        }
    };
    let tls_config = builder
        .with_single_cert(identity.cert_chain.clone(), identity.key.clone_key())
        .map_err(|error| {
            SecureError::TlsMaterial(format!("server certificate/key rejected: {error}"))
        })?;
    Ok((Arc::new(tls_config), require_client_cert))
}

/// Client credentials accepted by [`SecureConnector::connect_with`].
///
/// The variant selects the authentication method carried in the protocol's
/// `AuthHello`; the server dispatches to the matching store and never falls
/// back to the other method. `Debug` is redacted by the underlying credential
/// types.
#[derive(Debug)]
pub enum ClientCredentials<'a> {
    /// HMAC-SHA256 pre-shared-key challenge-response credentials.
    Psk(&'a AuthCredentials),
    /// Password credentials, sent only inside the TLS session.
    Password(&'a PasswordCredentials),
}

/// Blocking TLS client connector with pinned trust anchors.
///
/// Built from one or more PEM root certificates; only those roots are trusted.
/// The connector can be reused for many sequential or concurrent (on different
/// threads) connect calls. TLS 1.2 and TLS 1.3 are offered with rustls' safe
/// default cipher suites from the `ring` provider; certificate chain and
/// hostname verification are always on and there is no API to disable them.
///
/// A connector built with [`SecureConnector::with_client_identity`] also
/// presents a client certificate chain when the server requests one (mutual
/// TLS); server verification is unchanged.
pub struct SecureConnector {
    tls_config: Arc<ClientConfig>,
    config: SecureConfig,
}

impl fmt::Debug for SecureConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecureConnector")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl SecureConnector {
    /// Build a connector trusting exactly the PEM root certificate(s) in
    /// `root_cert_pem` with [`SecureConfig::default`], presenting no client
    /// certificate.
    ///
    /// The PEM must contain one or more `CERTIFICATE` blocks and nothing else;
    /// every certificate must be a valid trust anchor. Empty input, malformed
    /// PEM, other item kinds, or unparsable certificates are rejected with
    /// [`SecureError::TlsMaterial`]. System trust stores and `webpki-roots` are
    /// never consulted.
    pub fn new(root_cert_pem: &str) -> Result<Self, SecureError> {
        Self::new_with_config(root_cert_pem, SecureConfig::default())
    }

    /// Like [`SecureConnector::new`], with an explicit [`SecureConfig`].
    ///
    /// The configuration is validated first. `io_timeout`, `limits` and
    /// `max_auth_frame_bytes` apply to every connection; `handshake_timeout`
    /// caps the handshake+auth phase together with the per-call `timeout`.
    /// `rate_limit` is a server-side setting and is unused by the connector.
    pub fn new_with_config(root_cert_pem: &str, config: SecureConfig) -> Result<Self, SecureError> {
        config.validate()?;
        let tls_config = build_client_tls_config(root_cert_pem, None)?;
        Ok(Self { tls_config, config })
    }

    /// Build a connector for mutual TLS: trust exactly `root_cert_pem`, present
    /// the client certificate chain and private key from
    /// `client_cert_chain_pem` / `client_key_pem`, and use
    /// [`SecureConfig::default`].
    ///
    /// Server certificate and hostname verification remain fully enforced;
    /// the client identity only adds a client certificate. Empty or malformed
    /// roots, an invalid client chain/key, a key that does not match the
    /// client leaf certificate, or an invalid configuration are rejected with
    /// [`SecureError::TlsMaterial`] / [`SecureError::InvalidConfig`].
    pub fn with_client_identity(
        root_cert_pem: &str,
        client_cert_chain_pem: &str,
        client_key_pem: &str,
    ) -> Result<Self, SecureError> {
        Self::with_client_identity_and_config(
            root_cert_pem,
            client_cert_chain_pem,
            client_key_pem,
            SecureConfig::default(),
        )
    }

    /// Like [`SecureConnector::with_client_identity`], with an explicit
    /// [`SecureConfig`].
    pub fn with_client_identity_and_config(
        root_cert_pem: &str,
        client_cert_chain_pem: &str,
        client_key_pem: &str,
        config: SecureConfig,
    ) -> Result<Self, SecureError> {
        config.validate()?;
        let identity = ClientIdentity::from_pem(client_cert_chain_pem, client_key_pem)?;
        let tls_config = build_client_tls_config(root_cert_pem, Some(identity))?;
        Ok(Self { tls_config, config })
    }

    /// The connector's configuration.
    pub fn config(&self) -> &SecureConfig {
        &self.config
    }

    /// Connect to `addr`, complete the verified TLS handshake, authenticate
    /// with PSK `creds`, and return only after both sides have proven
    /// possession of the shared secret.
    ///
    /// Equivalent to [`SecureConnector::connect_with`] with
    /// [`ClientCredentials::Psk`]; see that method for the full error and
    /// timeout contract.
    pub fn connect(
        &self,
        addr: SocketAddr,
        server_name: &str,
        creds: &AuthCredentials,
        timeout: Duration,
    ) -> Result<SecureConnection, SecureError> {
        self.connect_with(addr, server_name, ClientCredentials::Psk(creds), timeout)
    }

    /// Connect to `addr`, complete the verified TLS handshake, authenticate
    /// with password `creds`, and return only after the server accepted the
    /// password (fresh-nonce-bound `PasswordAccept`).
    ///
    /// Equivalent to [`SecureConnector::connect_with`] with
    /// [`ClientCredentials::Password`]. The password is sent only as TLS
    /// application data after the handshake and a server `Challenge`.
    pub fn connect_password(
        &self,
        addr: SocketAddr,
        server_name: &str,
        creds: &PasswordCredentials,
        timeout: Duration,
    ) -> Result<SecureConnection, SecureError> {
        self.connect_with(
            addr,
            server_name,
            ClientCredentials::Password(creds),
            timeout,
        )
    }

    /// Connect to `addr`, complete the verified TLS handshake, authenticate
    /// with `creds` (PSK or password), and return the established connection.
    ///
    /// `timeout` bounds `TcpStream::connect_timeout` and, together with
    /// `SecureConfig::handshake_timeout`, the TLS handshake plus
    /// authentication: the smaller of the two is used as that phase's
    /// deadline. `server_name` must be a valid DNS name or IP address and is
    /// verified against the server certificate by rustls (an IP literal is
    /// checked against IP SANs, not DNS SANs). When the connector was built
    /// with a client identity, that certificate is presented during the
    /// handshake and the server's certificate is still fully verified.
    ///
    /// Errors:
    ///
    /// * [`SecureError::InvalidServerName`] if `server_name` does not parse.
    /// * [`SecureError::InvalidConfig`] if `timeout` is zero.
    /// * [`SecureError::Io`] / [`SecureError::Tls`] for TCP failures, socket
    ///   timeouts, certificate/name verification failures, missing client
    ///   certificate rejections by an mTLS server, and other rustls protocol
    ///   failures.
    /// * [`SecureError::AuthFailed`] if the server rejects the credentials or
    ///   fails to confirm them; [`SecureError::Auth`] for authentication
    ///   protocol violations.
    ///
    /// On any error the underlying socket is closed and no connection object
    /// is returned. The returned [`SecureConnection::peer_cert_sha256`] is
    /// always `Some` for a client connection (the verified server leaf
    /// certificate).
    pub fn connect_with(
        &self,
        addr: SocketAddr,
        server_name: &str,
        creds: ClientCredentials<'_>,
        timeout: Duration,
    ) -> Result<SecureConnection, SecureError> {
        if timeout.is_zero() {
            return Err(SecureError::InvalidConfig(
                "connect timeout must be non-zero".to_owned(),
            ));
        }
        let server_name = ServerName::try_from(server_name)
            .map_err(|_| SecureError::InvalidServerName)?
            .to_owned();

        let tcp = TcpStream::connect_timeout(&addr, timeout)?;
        tcp.set_nodelay(true)?;
        let budget = timeout.min(self.config.handshake_timeout);
        let deadline = Instant::now()
            .checked_add(budget)
            .ok_or_else(|| SecureError::InvalidConfig("connect timeout is too large".to_owned()))?;
        let mut stream = {
            let conn = ClientConnection::new(Arc::clone(&self.tls_config), server_name)
                .map_err(tls_config_error("TLS client setup failed"))?;
            StreamOwned::new(conn, DeadlineStream::new(tcp, deadline))
        };

        while stream.conn.is_handshaking() {
            let StreamOwned { conn, sock } = &mut stream;
            let (read, written) = conn.complete_io(sock).map_err(classify_io)?;
            if read == 0 && written == 0 {
                return Err(SecureError::Tls(
                    "TLS handshake made no progress".to_owned(),
                ));
            }
        }
        // Defense in depth: a verified rustls handshake always carries a
        // certificate chain, and rustls has already validated it against the
        // configured roots and `server_name`.
        let peer_cert = stream
            .conn
            .peer_certificates()
            .and_then(|certs| certs.first())
            .cloned();
        let Some(peer_cert) = peer_cert else {
            return Err(SecureError::Tls(
                "server did not present a certificate".to_owned(),
            ));
        };
        let peer_cert_sha256 = certificate_sha256(&peer_cert);

        let peer_identity = match creds {
            ClientCredentials::Psk(creds) => {
                auth::authenticate_client_psk(&mut stream, creds, self.config.max_auth_frame_bytes)?
            }
            ClientCredentials::Password(creds) => auth::authenticate_client_password(
                &mut stream,
                creds,
                self.config.max_auth_frame_bytes,
            )?,
        };

        let (conn, sock) = stream.into_parts();
        let tcp = sock.into_inner();
        configure_io(&tcp, self.config.io_timeout)?;
        Ok(SecureConnection::new(
            SecureStream::Client(StreamOwned::new(conn, tcp)),
            peer_identity,
            Some(peer_cert_sha256),
            self.config.limits,
        ))
    }
}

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

impl SecureServer {
    /// Bind a PSK-only server listener (no client certificates) on `addr` with
    /// [`SecureConfig::default`].
    ///
    /// `identity` supplies the server certificate chain and key; rustls
    /// rejects an invalid key or a key that does not match the leaf
    /// certificate with [`SecureError::TlsMaterial`]. `auth` is the bounded
    /// user store consulted for every accepted connection.
    pub fn bind(
        addr: impl ToSocketAddrs,
        identity: ServerIdentity,
        auth: AuthStore,
    ) -> Result<Self, SecureError> {
        Self::bind_with_config(addr, identity, auth, SecureConfig::default())
    }

    /// Like [`SecureServer::bind`], with an explicit [`SecureConfig`].
    ///
    /// The configuration is validated first. `handshake_timeout` bounds the
    /// TLS handshake plus authentication of each accepted connection,
    /// `io_timeout` applies to later message I/O, `max_auth_frame_bytes` caps
    /// authentication frames, `limits` governs link frames, and `rate_limit`
    /// controls failure lockouts and bucket capacity.
    pub fn bind_with_config(
        addr: impl ToSocketAddrs,
        identity: ServerIdentity,
        auth: AuthStore,
        config: SecureConfig,
    ) -> Result<Self, SecureError> {
        Self::bind_with_auth_config(addr, identity, ServerAuth::psk(auth), None, config)
    }

    /// Bind a password-only server listener (no client certificates) with
    /// [`SecureConfig::default`].
    ///
    /// Clients must authenticate with `AuthHello` method password against
    /// `passwords`; PSK hellos are rejected as a method mismatch.
    pub fn bind_password(
        addr: impl ToSocketAddrs,
        identity: ServerIdentity,
        passwords: PasswordStore,
    ) -> Result<Self, SecureError> {
        Self::bind_password_with_config(addr, identity, passwords, SecureConfig::default())
    }

    /// Like [`SecureServer::bind_password`], with an explicit [`SecureConfig`].
    pub fn bind_password_with_config(
        addr: impl ToSocketAddrs,
        identity: ServerIdentity,
        passwords: PasswordStore,
        config: SecureConfig,
    ) -> Result<Self, SecureError> {
        Self::bind_with_auth_config(
            addr,
            identity,
            ServerAuth::password(passwords),
            None,
            config,
        )
    }

    /// Bind a mutual-TLS PSK server listener on `addr` with
    /// [`SecureConfig::default`].
    ///
    /// `client_roots_pem` must contain one or more client CA certificates;
    /// rustls verifies the client certificate chain against exactly these
    /// roots and *requires* a client certificate (there is no optional or
    /// skip mode). Empty, malformed, non-certificate, or unusable PEM is
    /// rejected with [`SecureError::TlsMaterial`]. A self-signed client leaf
    /// is not trusted unless the operator explicitly places that certificate
    /// (or its CA) in `client_roots_pem` as a trust anchor.
    pub fn bind_mtls(
        addr: impl ToSocketAddrs,
        identity: ServerIdentity,
        auth: AuthStore,
        client_roots_pem: &str,
    ) -> Result<Self, SecureError> {
        Self::bind_mtls_with_config(
            addr,
            identity,
            auth,
            client_roots_pem,
            SecureConfig::default(),
        )
    }

    /// Like [`SecureServer::bind_mtls`], with an explicit [`SecureConfig`].
    pub fn bind_mtls_with_config(
        addr: impl ToSocketAddrs,
        identity: ServerIdentity,
        auth: AuthStore,
        client_roots_pem: &str,
        config: SecureConfig,
    ) -> Result<Self, SecureError> {
        Self::bind_with_auth_config(
            addr,
            identity,
            ServerAuth::psk(auth),
            Some(client_roots_pem),
            config,
        )
    }

    /// Bind a mutual-TLS password server listener on `addr` with
    /// [`SecureConfig::default`].
    ///
    /// The client certificate chain is verified against `client_roots_pem` and
    /// is mandatory; only after that TLS succeeds does the password exchange
    /// run against `passwords`.
    pub fn bind_password_mtls(
        addr: impl ToSocketAddrs,
        identity: ServerIdentity,
        passwords: PasswordStore,
        client_roots_pem: &str,
    ) -> Result<Self, SecureError> {
        Self::bind_password_mtls_with_config(
            addr,
            identity,
            passwords,
            client_roots_pem,
            SecureConfig::default(),
        )
    }

    /// Like [`SecureServer::bind_password_mtls`], with an explicit
    /// [`SecureConfig`].
    pub fn bind_password_mtls_with_config(
        addr: impl ToSocketAddrs,
        identity: ServerIdentity,
        passwords: PasswordStore,
        client_roots_pem: &str,
        config: SecureConfig,
    ) -> Result<Self, SecureError> {
        Self::bind_with_auth_config(
            addr,
            identity,
            ServerAuth::password(passwords),
            Some(client_roots_pem),
            config,
        )
    }

    /// Bind a server listener with an explicit [`ServerAuth`] configuration
    /// (PSK-only, password-only, or either) and no client certificates.
    pub fn bind_with_auth(
        addr: impl ToSocketAddrs,
        identity: ServerIdentity,
        auth: ServerAuth,
        config: SecureConfig,
    ) -> Result<Self, SecureError> {
        Self::bind_with_auth_config(addr, identity, auth, None, config)
    }

    /// Bind a mutual-TLS server listener with an explicit [`ServerAuth`]
    /// configuration and mandatory client certificate verification against
    /// `client_roots_pem`.
    pub fn bind_mtls_with_auth(
        addr: impl ToSocketAddrs,
        identity: ServerIdentity,
        auth: ServerAuth,
        client_roots_pem: &str,
        config: SecureConfig,
    ) -> Result<Self, SecureError> {
        Self::bind_with_auth_config(addr, identity, auth, Some(client_roots_pem), config)
    }

    fn bind_with_auth_config(
        addr: impl ToSocketAddrs,
        identity: ServerIdentity,
        auth: ServerAuth,
        client_roots_pem: Option<&str>,
        config: SecureConfig,
    ) -> Result<Self, SecureError> {
        config.validate()?;
        let limiter = RateLimiter::new(config.rate_limit.clone())?;
        let client_roots = match client_roots_pem {
            None => None,
            Some(pem) => Some(Arc::new(build_client_root_store(
                pem,
                "client root certificate",
            )?)),
        };
        let (tls_config, require_client_cert) =
            build_server_tls_config(&identity, client_roots.as_deref())?;
        let listener = TcpListener::bind(addr)?;
        Ok(Self {
            listener,
            tls: RwLock::new(TlsServerState {
                config: tls_config,
                require_client_cert,
                identity,
                client_roots,
            }),
            auth: RwLock::new(auth),
            limiter: Mutex::new(limiter),
            config: RwLock::new(config),
        })
    }

    /// The actual local address the listener is bound to (useful with port
    /// `0`).
    pub fn local_addr(&self) -> Result<SocketAddr, SecureError> {
        Ok(self.listener.local_addr()?)
    }

    /// A snapshot of the server's current configuration.
    ///
    /// The configuration is held behind interior mutability so
    /// [`SecureServer::update_config`] can hot update it; each `accept` uses
    /// the snapshot taken when the connection was accepted.
    pub fn config(&self) -> SecureConfig {
        self.config_snapshot()
    }

    /// Hot-swap the authentication stores used by future `accept` calls.
    ///
    /// Connections already in the TLS/authentication phase keep the snapshot
    /// they started with. For per-credential rotation without replacing the
    /// whole configuration, use [`SecureServer::rotate_psk`],
    /// [`SecureServer::retire_psk`], [`SecureServer::set_password`], and
    /// [`SecureServer::remove_password`].
    pub fn replace_auth(&self, auth: ServerAuth) {
        *self
            .auth
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = auth;
    }

    /// Add a new PSK key for `username` in the active PSK store and make it
    /// the user's current key, returning the new never-reused key id.
    ///
    /// Works for both [`ServerAuth::Psk`] and [`ServerAuth::PskOrPassword`]
    /// (the password store is left untouched). The previous current key
    /// remains stored as a previous key and stays valid for new connections
    /// until retired with [`SecureServer::retire_psk`] or removed. Rotations
    /// are serialized under the auth write lock; the updated store snapshot is
    /// installed atomically so handshakes already in flight keep the snapshot
    /// they started with and established connections are unaffected.
    ///
    /// Errors:
    ///
    /// * [`SecureError::NoPskStore`] if the server has no PSK store
    ///   (password-only configuration).
    /// * [`SecureError::UnknownUser`] if `username` is not in the PSK store.
    /// * [`SecureError::PskKeyLimitExceeded`] if the per-user key limit is
    ///   reached; existing keys are left untouched.
    /// * [`SecureError::InvalidUsername`] / [`SecureError::PskKeyIdExhausted`]
    ///   from the underlying store.
    pub fn rotate_psk(
        &self,
        username: &str,
        new_secret: [u8; AUTH_SECRET_LEN],
    ) -> Result<PskKeyId, SecureError> {
        let mut auth = self
            .auth
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &mut *auth {
            ServerAuth::Psk(store) => Arc::make_mut(store).rotate_psk(username, new_secret),
            ServerAuth::PskOrPassword { psk, .. } => {
                Arc::make_mut(psk).rotate_psk(username, new_secret)
            }
            ServerAuth::Password(_) => Err(SecureError::NoPskStore),
        }
    }

    /// Remove one previous PSK key of `username` from the active PSK store.
    ///
    /// Works for both [`ServerAuth::Psk`] and [`ServerAuth::PskOrPassword`]
    /// (the password store is left untouched). Returns `Ok(true)` if the key
    /// existed and was removed, `Ok(false)` for an unknown user or key id, and
    /// [`SecureError::CannotRetireCurrentPskKey`] when asked to remove the
    /// current key (or the reserved key id `0`). The update is applied under
    /// the auth write lock to a copy-on-write snapshot, so in-flight handshakes
    /// keep their snapshot and established connections are unaffected.
    ///
    /// Fails with [`SecureError::NoPskStore`] if the server has no PSK store.
    pub fn retire_psk(&self, username: &str, key_id: PskKeyId) -> Result<bool, SecureError> {
        let mut auth = self
            .auth
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &mut *auth {
            ServerAuth::Psk(store) => Arc::make_mut(store).retire_psk(username, key_id),
            ServerAuth::PskOrPassword { psk, .. } => {
                Arc::make_mut(psk).retire_psk(username, key_id)
            }
            ServerAuth::Password(_) => Err(SecureError::NoPskStore),
        }
    }

    /// List the PSK key ids stored for `username` in the active PSK store
    /// (ascending id order, with the current key marked).
    ///
    /// Works for both [`ServerAuth::Psk`] and [`ServerAuth::PskOrPassword`].
    /// Returns an empty vector for an unknown user and never exposes secret
    /// bytes. Fails with [`SecureError::NoPskStore`] if the server has no PSK
    /// store.
    pub fn psk_keys(&self, username: &str) -> Result<Vec<PskKeyInfo>, SecureError> {
        let auth = self
            .auth
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &*auth {
            ServerAuth::Psk(store) => Ok(store.psk_keys(username)),
            ServerAuth::PskOrPassword { psk, .. } => Ok(psk.psk_keys(username)),
            ServerAuth::Password(_) => Err(SecureError::NoPskStore),
        }
    }

    /// Set or replace `username`'s password in the active password store,
    /// effective for future accepts.
    ///
    /// Works for both [`ServerAuth::Password`] and
    /// [`ServerAuth::PskOrPassword`] (the PSK store is left untouched). The
    /// new Argon2id PHC hash is computed with the store's policy and hasher
    /// parameters *before* the server's auth write lock is taken, so hashing
    /// does not block concurrent accepts or rotations; only the short
    /// copy-on-write snapshot swap is serialized. The old password stops being
    /// accepted as soon as the new snapshot is installed; already
    /// authenticated connections are unaffected.
    ///
    /// Errors:
    ///
    /// * [`SecureError::NoPasswordStore`] if the server has no password store.
    /// * [`SecureError::InvalidUsername`] / [`SecureError::InvalidPassword`]
    ///   if the username or password violates the store policy.
    /// * [`SecureError::PasswordStoreFull`] if the store is at capacity and
    ///   the user does not exist yet.
    pub fn set_password(&self, username: &str, new_password: &str) -> Result<(), SecureError> {
        let snapshot = self.auth_snapshot();
        let store = snapshot
            .password_store()
            .ok_or(SecureError::NoPasswordStore)?;
        validate_username(username)?;
        // Hash outside the auth lock: Argon2id is deliberately expensive and
        // must not stall concurrent accepts or rotations.
        let phc = store.hash_password(new_password)?;
        let mut auth = self
            .auth
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &mut *auth {
            ServerAuth::Password(store) => {
                let store = Arc::make_mut(store);
                if !store.password_within_policy(new_password) {
                    return Err(SecureError::InvalidPassword);
                }
                store.set_hash(username, &phc)
            }
            ServerAuth::PskOrPassword { password, .. } => {
                let store = Arc::make_mut(password);
                if !store.password_within_policy(new_password) {
                    return Err(SecureError::InvalidPassword);
                }
                store.set_hash(username, &phc)
            }
            ServerAuth::Psk(_) => Err(SecureError::NoPasswordStore),
        }
    }

    /// Remove `username`'s password from the active password store, returning
    /// `true` if the user existed.
    ///
    /// Works for both [`ServerAuth::Password`] and
    /// [`ServerAuth::PskOrPassword`] (the PSK store is left untouched). Future
    /// accepts for the user fail authentication; already authenticated
    /// connections are unaffected. Fails with
    /// [`SecureError::NoPasswordStore`] if the server has no password store.
    pub fn remove_password(&self, username: &str) -> Result<bool, SecureError> {
        let mut auth = self
            .auth
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &mut *auth {
            ServerAuth::Password(store) => Ok(Arc::make_mut(store).remove(username)),
            ServerAuth::PskOrPassword { password, .. } => {
                Ok(Arc::make_mut(password).remove(username))
            }
            ServerAuth::Psk(_) => Err(SecureError::NoPasswordStore),
        }
    }

    /// Hot-rotate the server certificate chain and private key used by future
    /// accepts.
    ///
    /// The new rustls [`ServerConfig`] is built from `identity` with the same
    /// validation as the `bind*` constructors and with the current mTLS
    /// settings preserved: on an mTLS listener the mandatory client
    /// certificate verifier built from the current client roots is kept, and
    /// on a plain listener `with_no_client_auth` stays in place. The new
    /// identity is installed only after rustls accepts the certificate/key
    /// pair; malformed material, a key that does not match the leaf
    /// certificate, or an invalid chain fails with
    /// [`SecureError::TlsMaterial`] and leaves the previous configuration
    /// completely unchanged. In-flight handshakes keep the snapshot they
    /// started with; established [`SecureConnection`]s keep using their
    /// existing TLS session. Rotation is serialized with
    /// [`SecureServer::rotate_client_roots`] under the TLS write lock.
    pub fn rotate_tls_identity(&self, identity: ServerIdentity) -> Result<(), SecureError> {
        let mut state = self
            .tls
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (config, require_client_cert) =
            build_server_tls_config(&identity, state.client_roots.as_deref())?;
        state.config = config;
        state.require_client_cert = require_client_cert;
        state.identity = identity;
        Ok(())
    }

    /// Hot-rotate the client trust anchors of a mutual-TLS listener while
    /// keeping the current server certificate/key pair.
    ///
    /// Only valid on an mTLS listener built with one of the `*_mtls*`
    /// constructors: the client certificate requirement is preserved and the
    /// new roots are validated exactly like at bind time. On success, clients
    /// presenting certificates chained to the new roots are accepted for
    /// future accepts, certificates chained only to removed roots are rejected
    /// at the TLS handshake, and the server identity is unchanged. Invalid or
    /// empty PEM fails with [`SecureError::TlsMaterial`] and leaves the old
    /// roots and config serving. Calling this on a non-mTLS listener fails
    /// with [`SecureError::NotMtlsServer`] (a plain listener never starts
    /// requesting client certificates through this method). In-flight
    /// handshakes keep their snapshot; established connections are unaffected.
    pub fn rotate_client_roots(&self, client_roots_pem: &str) -> Result<(), SecureError> {
        let mut state = self
            .tls
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !state.require_client_cert || state.client_roots.is_none() {
            return Err(SecureError::NotMtlsServer);
        }
        let roots = Arc::new(build_client_root_store(
            client_roots_pem,
            "client root certificate",
        )?);
        let (config, require_client_cert) =
            build_server_tls_config(&state.identity, Some(roots.as_ref()))?;
        state.config = config;
        state.require_client_cert = require_client_cert;
        state.client_roots = Some(roots);
        Ok(())
    }

    /// Hot-update the server configuration used by future `accept` calls.
    ///
    /// The new configuration is validated first; on error nothing changes and
    /// [`SecureError::InvalidConfig`] is returned. If `rate_limit` differs
    /// from the current configuration the rate limiter is rebuilt with the
    /// new settings (clearing its buckets); otherwise existing buckets and
    /// lockouts are preserved. In-flight connections keep the snapshot they
    /// started with.
    pub fn update_config(&self, config: SecureConfig) -> Result<(), SecureError> {
        config.validate()?;
        let replacement = if config.rate_limit != self.config_snapshot().rate_limit {
            Some(RateLimiter::new(config.rate_limit.clone())?)
        } else {
            None
        };
        if let Some(limiter) = replacement {
            *self.lock_limiter() = limiter;
        }
        *self
            .config
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = config;
        Ok(())
    }

    fn lock_limiter(&self) -> MutexGuard<'_, RateLimiter> {
        self.limiter
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn tls_snapshot(&self) -> (Arc<ServerConfig>, bool) {
        let state = self
            .tls
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (Arc::clone(&state.config), state.require_client_cert)
    }

    fn auth_snapshot(&self) -> ServerAuth {
        self.auth
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn config_snapshot(&self) -> SecureConfig {
        self.config
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn record_ip_failure(&self, peer: IpAddr) {
        let now = Instant::now();
        self.lock_limiter().record_failure(peer, None, now);
    }

    /// Block until one TCP connection arrives, then run the rate-limit check,
    /// the TLS handshake (including mandatory client certificate verification
    /// on mTLS listeners), and the application authentication exchange on it.
    ///
    /// Flow and errors:
    ///
    /// 1. After `accept` returns the peer address, the peer IP is checked
    ///    against the rate limiter *before* any TLS work. A locked IP is
    ///    dropped immediately and `accept` returns
    ///    [`SecureError::RateLimited`] with the remaining backoff; the
    ///    listener stays usable.
    /// 2. The TLS handshake runs under `handshake_timeout`. Handshake
    ///    failures (garbage bytes, plaintext, bad server trust, missing or
    ///    untrusted client certificate on an mTLS listener, timeouts) return
    ///    [`SecureError::Tls`] / [`SecureError::Io`], are recorded as an IP
    ///    failure, and leave the listener usable.
    /// 3. On mTLS listeners the server additionally requires rustls to report
    ///    a verified peer certificate before continuing.
    /// 4. The authentication exchange selected by `AuthHello` runs. After the
    ///    username is known the limiter is checked again for the IP and
    ///    username before a `Challenge` or any expensive verification; a
    ///    locked peer yields [`SecureError::RateLimited`]. Authentication and
    ///    protocol failures are recorded against the IP (and username once
    ///    known); success clears both buckets and returns a
    ///    [`SecureConnection`] whose [`SecureConnection::peer_identity`] names
    ///    the user and whose [`SecureConnection::peer_cert_sha256`] holds the
    ///    verified client certificate hash on mTLS listeners (`None` on plain
    ///    listeners).
    ///
    /// This call itself blocks until a TCP connection is available; use it on
    /// a dedicated thread for concurrency. `accept` takes `&self` and may be
    /// called from several threads or share the server with hot-update calls.
    pub fn accept(&self) -> Result<SecureConnection, SecureError> {
        let (tcp, peer) = self.listener.accept()?;
        let peer_ip = peer.ip();
        let config = self.config_snapshot();
        let (tls_config, require_client_cert) = self.tls_snapshot();
        let auth_state = self.auth_snapshot();

        // 1. Coarse per-IP check before any TLS or authentication work.
        {
            let now = Instant::now();
            let mut limiter = self.lock_limiter();
            limiter.prune(now);
            if let Err(limited) = limiter.check(peer_ip, None, now) {
                return Err(SecureError::RateLimited {
                    retry_after: limited.retry_after,
                });
            }
        }

        tcp.set_nodelay(true)?;
        let deadline = Instant::now()
            .checked_add(config.handshake_timeout)
            .ok_or_else(|| {
                SecureError::InvalidConfig("handshake_timeout is too large".to_owned())
            })?;
        let mut stream = {
            let conn = match ServerConnection::new(Arc::clone(&tls_config)) {
                Ok(conn) => conn,
                Err(error) => {
                    self.record_ip_failure(peer_ip);
                    return Err(SecureError::Tls(format!(
                        "TLS server setup failed: {error}"
                    )));
                }
            };
            StreamOwned::new(conn, DeadlineStream::new(tcp, deadline))
        };

        // 2. TLS handshake (with mandatory client certificate verification on
        //    mTLS listeners; rustls aborts the handshake if verification fails).
        while stream.conn.is_handshaking() {
            let StreamOwned { conn, sock } = &mut stream;
            let outcome = conn.complete_io(sock).map_err(classify_io);
            match outcome {
                Ok((0, 0)) => {
                    self.record_ip_failure(peer_ip);
                    return Err(SecureError::Tls(
                        "TLS handshake made no progress".to_owned(),
                    ));
                }
                Ok(_) => {}
                Err(error) => {
                    self.record_ip_failure(peer_ip);
                    return Err(error);
                }
            }
        }

        // 3. Client certificate evidence. On an mTLS listener rustls only
        //    completes the handshake after verifying the client chain against
        //    the configured roots; the presence check is defense in depth.
        let peer_cert = stream
            .conn
            .peer_certificates()
            .and_then(|certs| certs.first())
            .cloned();
        if require_client_cert && peer_cert.is_none() {
            self.record_ip_failure(peer_ip);
            return Err(SecureError::Tls(
                "client did not present a certificate".to_owned(),
            ));
        }
        let peer_cert_sha256 = peer_cert.as_ref().map(certificate_sha256);

        // 4. Application authentication. This performs its own rate-limit
        //    check after AuthHello (before Challenge / HMAC / Argon2id) and
        //    records failures and success in the limiter.
        let peer_identity = auth::authenticate_server(
            &mut stream,
            &auth_state,
            config.max_auth_frame_bytes,
            &self.limiter,
            peer_ip,
        )?;

        let (conn, sock) = stream.into_parts();
        let tcp = sock.into_inner();
        configure_io(&tcp, config.io_timeout)?;
        Ok(SecureConnection::new(
            SecureStream::Server(StreamOwned::new(conn, tcp)),
            peer_identity,
            peer_cert_sha256,
            config.limits,
        ))
    }
}

/// Established, mutually authenticated TLS connection.
///
/// Wraps either `StreamOwned<ClientConnection, TcpStream>` or
/// `StreamOwned<ServerConnection, TcpStream>`; the stream is private so all
/// bytes written or read as messages pass through the bounded `trit-link`
/// framing helpers. Obtained only from [`SecureConnector::connect`] /
/// [`SecureConnector::connect_password`] / [`SecureConnector::connect_with`]
/// or [`SecureServer::accept`] after TLS verification (including mandatory
/// client certificates on mTLS listeners) and application authentication have
/// both succeeded.
pub struct SecureConnection {
    stream: SecureStream,
    peer_identity: String,
    peer_cert_sha256: Option<String>,
    limits: Limits,
}

enum SecureStream {
    Client(StreamOwned<ClientConnection, TcpStream>),
    Server(StreamOwned<ServerConnection, TcpStream>),
}

impl SecureStream {
    fn send_message(&mut self, message: &Message) -> Result<(), SecureError> {
        match self {
            Self::Client(stream) => write_link_frame(stream, message),
            Self::Server(stream) => write_link_frame(stream, message),
        }
    }

    fn recv_message(&mut self, limits: &Limits) -> Result<Option<Message>, SecureError> {
        match self {
            Self::Client(stream) => read_link_frame(stream, limits),
            Self::Server(stream) => read_link_frame(stream, limits),
        }
    }

    fn close_notify(&mut self) {
        match self {
            Self::Client(stream) => {
                stream.conn.send_close_notify();
                let _ = stream.flush();
            }
            Self::Server(stream) => {
                stream.conn.send_close_notify();
                let _ = stream.flush();
            }
        }
    }
}

fn write_link_frame<W: Write>(stream: &mut W, message: &Message) -> Result<(), SecureError> {
    // `write_frame` performs `write_all` of the encoded frame without flushing.
    trit_link::write_frame(stream, message).map_err(SecureError::from)?;
    stream.flush().map_err(classify_io)?;
    Ok(())
}

fn read_link_frame<R: Read>(
    stream: &mut R,
    limits: &Limits,
) -> Result<Option<Message>, SecureError> {
    match trit_link::read_frame(stream, limits) {
        Ok(message) => Ok(message),
        Err(WireError::Io(error)) => Err(classify_io(error)),
        Err(error) => Err(SecureError::Link(error)),
    }
}

impl SecureConnection {
    fn new(
        stream: SecureStream,
        peer_identity: String,
        peer_cert_sha256: Option<String>,
        limits: Limits,
    ) -> Self {
        Self {
            stream,
            peer_identity,
            peer_cert_sha256,
            limits,
        }
    }

    /// The username proven by the authentication exchange: the client's user
    /// on the server side, and the username the client authenticated as on the
    /// client side (PSK or password, according to the method used).
    pub fn peer_identity(&self) -> &str {
        &self.peer_identity
    }

    /// Whether this connection is the client side of the TLS session.
    pub fn is_client(&self) -> bool {
        matches!(self.stream, SecureStream::Client(_))
    }

    /// Lowercase hex SHA-256 digest of the peer's verified leaf certificate
    /// DER, or `None` when the peer presented no certificate.
    ///
    /// On a client connection this is always `Some` (the verified server
    /// certificate). On a server connection it is `Some` only when the client
    /// presented a certificate that rustls verified — which an mTLS listener
    /// requires and a plain listener never requests (`None`). The digest is
    /// computed over the leaf DER bytes as recorded by rustls after the
    /// handshake.
    pub fn peer_cert_sha256(&self) -> Option<String> {
        self.peer_cert_sha256.clone()
    }

    /// Whether the peer presented a verified certificate
    /// (`peer_cert_sha256().is_some()`).
    pub fn has_peer_certificate(&self) -> bool {
        self.peer_cert_sha256.is_some()
    }

    /// Encode one `trit-link` message, write the whole frame through TLS, and
    /// flush it to the socket.
    ///
    /// Fails with [`SecureError::LinkFrameTooLarge`] without writing anything
    /// if the encoded frame exceeds `SecureConfig::limits.max_frame_bytes`, and
    /// with [`SecureError::Io`] or [`SecureError::Tls`] if the transport fails.
    pub fn send_message(&mut self, message: &Message) -> Result<(), SecureError> {
        let frame_len = trit_link::encode(message).len();
        if frame_len > self.limits.max_frame_bytes {
            return Err(SecureError::LinkFrameTooLarge {
                len: frame_len,
                limit: self.limits.max_frame_bytes,
            });
        }
        self.stream.send_message(message)
    }

    /// Read one `trit-link` frame with the configured [`Limits`].
    ///
    /// The frame header, including the declared length, is validated against
    /// `limits` before the payload buffer is allocated. Returns `Ok(None)` on a
    /// clean TLS shutdown (a `close_notify` at a frame boundary). Malformed
    /// links fail with [`SecureError::Link`]; timeouts, a truncated frame, or
    /// a connection closed without `close_notify` fail with
    /// [`SecureError::Io`]/[`SecureError::Tls`]. No error path panics.
    pub fn recv_message(&mut self) -> Result<Option<Message>, SecureError> {
        self.stream.recv_message(&self.limits)
    }
}

impl Drop for SecureConnection {
    fn drop(&mut self) {
        // Best-effort clean TLS shutdown so the peer observes Ok(None) rather
        // than an unclean EOF. Errors are irrelevant while dropping.
        self.stream.close_notify();
    }
}

impl fmt::Debug for SecureConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecureConnection")
            .field("peer_identity", &self.peer_identity)
            .field("client", &self.is_client())
            .field("has_peer_certificate", &self.has_peer_certificate())
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}
