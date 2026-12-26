//! `SecureServer`: credentials, PSK, password, TLS identity and config rotation.
//!
//! Split out of `transport.rs` in round 107; same code, own module.

use super::*;

impl SecureServer {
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
}
