//! `SecureServer`: bind constructors and accessors.
//!
//! Split out of `transport.rs` in round 107; same code, own module.

use super::*;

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

    pub(super) fn bind_with_auth_config(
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
}
