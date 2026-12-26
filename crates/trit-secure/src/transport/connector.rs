//! Client credentials and the `SecureConnector`.
//!
//! Split out of `transport.rs` in round 107; same code, own module.

use super::*;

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
    pub(super) tls_config: Arc<ClientConfig>,
    pub(super) config: SecureConfig,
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
