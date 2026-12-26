//! `SecureServer`: snapshots, failure bookkeeping and accepting connections.
//!
//! Split out of `transport.rs` in round 107; same code, own module.

use super::*;

impl SecureServer {
    pub(super) fn lock_limiter(&self) -> MutexGuard<'_, RateLimiter> {
        self.limiter
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(super) fn tls_snapshot(&self) -> (Arc<ServerConfig>, bool) {
        let state = self
            .tls
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (Arc::clone(&state.config), state.require_client_cert)
    }

    pub(super) fn auth_snapshot(&self) -> ServerAuth {
        self.auth
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(super) fn config_snapshot(&self) -> SecureConfig {
        self.config
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(super) fn record_ip_failure(&self, peer: IpAddr) {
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
