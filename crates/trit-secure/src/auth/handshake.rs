//! Client/server authenticate handshakes and auth rate-limit bookkeeping.
//!
//! Split out of `auth.rs` in round 107; same code, own module.

use super::*;

pub(super) fn read_expected<S: Read>(
    stream: &mut S,
    max_frame_bytes: usize,
) -> Result<AuthFrame, SecureError> {
    match read_auth_frame(stream, max_frame_bytes).map_err(SecureError::Auth)? {
        Some(frame) => Ok(frame),
        None => Err(SecureError::Auth(AuthError::UnexpectedEof)),
    }
}

pub(super) fn unexpected_frame(expected: &'static str, found: &AuthFrame) -> SecureError {
    SecureError::Auth(AuthError::UnexpectedFrame {
        expected,
        found: found.name(),
    })
}

/// Validate the key id a server echoed in `Challenge` for a PSK request.
///
/// A request of `0` (current key) accepts any non-zero resolved id; a
/// non-zero request requires an exact match. Mismatches (including `0` when a
/// current key was requested) fail with [`SecureError::AuthFailed`].
pub(super) fn resolve_challenge_key_id(
    requested: PskKeyId,
    echoed: PskKeyId,
) -> Result<PskKeyId, SecureError> {
    let valid = if requested.is_current() {
        !echoed.is_current()
    } else {
        echoed == requested
    };
    if valid {
        Ok(echoed)
    } else {
        Err(SecureError::AuthFailed)
    }
}

/// Client half of PSK authentication, run on a TLS stream whose handshake has
/// already completed.
///
/// Sends AuthHello (method PSK, requested key id from the credentials),
/// expects Challenge, validates the resolved key id echoed by the server,
/// sends Response bound to that key id, then requires either a valid Accept
/// (proving the server knows the same secret for the same resolved key id) or
/// a generic AuthReject. Returns the authenticated username only after the
/// server's MAC has been verified.
pub(crate) fn authenticate_client_psk<S: Read + Write>(
    stream: &mut S,
    creds: &AuthCredentials,
    max_auth_frame_bytes: usize,
) -> Result<String, SecureError> {
    let random = SystemRandom::new();
    let client_nonce = random_nonce(&random)?;
    let requested_key_id = creds.key_id();
    write_auth_frame(
        stream,
        &AuthFrame::Hello {
            method: AuthMethod::Psk,
            name: creds.username().to_owned(),
            client_nonce,
            key_id: requested_key_id,
        },
    )
    .map_err(SecureError::Auth)?;

    let (resolved_key_id, server_nonce) = match read_expected(stream, max_auth_frame_bytes)? {
        AuthFrame::Challenge {
            key_id,
            server_nonce,
        } => (
            resolve_challenge_key_id(requested_key_id, key_id)?,
            server_nonce,
        ),
        // A server that does not accept this method rejects before Challenge.
        AuthFrame::Reject => return Err(SecureError::AuthFailed),
        other => return Err(unexpected_frame("Challenge", &other)),
    };

    let mac = client_mac(
        creds.secret(),
        AuthMethod::Psk,
        resolved_key_id,
        creds.username(),
        &client_nonce,
        &server_nonce,
    )?;
    write_auth_frame(stream, &AuthFrame::Response { mac }).map_err(SecureError::Auth)?;

    match read_expected(stream, max_auth_frame_bytes)? {
        AuthFrame::Accept { server_mac } => {
            let confirmed = verify_server_mac(
                creds.secret(),
                AuthMethod::Psk,
                resolved_key_id,
                creds.username(),
                &client_nonce,
                &server_nonce,
                &server_mac,
            )?;
            if confirmed {
                Ok(creds.username().to_owned())
            } else {
                Err(SecureError::AuthFailed)
            }
        }
        AuthFrame::Reject => Err(SecureError::AuthFailed),
        other => Err(unexpected_frame("Accept or AuthReject", &other)),
    }
}

/// Client half of password authentication, run on a TLS stream whose
/// handshake has already completed.
///
/// Sends AuthHello (method password, key id `0`), expects Challenge (which
/// must echo key id `0`), sends the password in a PasswordResponse frame, then
/// requires either a PasswordAccept echoing the challenge nonce of this
/// connection or a generic AuthReject. Returns the authenticated username only
/// after the echoed accept has been checked.
pub(crate) fn authenticate_client_password<S: Read + Write>(
    stream: &mut S,
    creds: &PasswordCredentials,
    max_auth_frame_bytes: usize,
) -> Result<String, SecureError> {
    let random = SystemRandom::new();
    let client_nonce = random_nonce(&random)?;
    write_auth_frame(
        stream,
        &AuthFrame::Hello {
            method: AuthMethod::Password,
            name: creds.username().to_owned(),
            client_nonce,
            key_id: PskKeyId::CURRENT,
        },
    )
    .map_err(SecureError::Auth)?;

    let server_nonce = match read_expected(stream, max_auth_frame_bytes)? {
        AuthFrame::Challenge {
            key_id,
            server_nonce,
        } => {
            if !key_id.is_current() {
                return Err(SecureError::Auth(AuthError::MalformedFrame));
            }
            server_nonce
        }
        AuthFrame::Reject => return Err(SecureError::AuthFailed),
        other => return Err(unexpected_frame("Challenge", &other)),
    };

    write_auth_frame(
        stream,
        &AuthFrame::PasswordResponse {
            password: Zeroizing::new(creds.password().to_vec()),
        },
    )
    .map_err(SecureError::Auth)?;

    match read_expected(stream, max_auth_frame_bytes)? {
        AuthFrame::PasswordAccept {
            server_nonce: echoed,
        } => {
            if echoed == server_nonce {
                Ok(creds.username().to_owned())
            } else {
                // The accept is not bound to this connection's challenge.
                Err(SecureError::AuthFailed)
            }
        }
        AuthFrame::Reject => Err(SecureError::AuthFailed),
        other => Err(unexpected_frame("PasswordAccept or AuthReject", &other)),
    }
}

pub(super) fn lock_limiter(limiter: &Mutex<RateLimiter>) -> MutexGuard<'_, RateLimiter> {
    limiter
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(super) fn record_auth_failure(
    limiter: &Mutex<RateLimiter>,
    peer: IpAddr,
    username: Option<&str>,
) {
    let now = Instant::now();
    lock_limiter(limiter).record_failure(peer, username, now);
}

pub(super) fn record_auth_success(limiter: &Mutex<RateLimiter>, peer: IpAddr, username: &str) {
    let now = Instant::now();
    lock_limiter(limiter).record_success(peer, Some(username), now);
}

/// Server half of authentication, run on a TLS stream whose handshake has
/// already completed.
///
/// Reads AuthHello, rejects methods not enabled by `auth`, checks the peer
/// and username against `limiter` *before* sending a Challenge or running any
/// verification, and then runs the PSK or password exchange selected by the
/// Hello method. Every failure except the pre-verification rate-limit
/// rejection is recorded against the peer IP (and the username once known);
/// success clears both buckets.
///
/// Unknown users, unknown or retired key ids, and wrong credentials receive
/// the same fixed `AuthReject` frame and [`SecureError::AuthFailed`], and do
/// the same class of verification work (one dummy HMAC-SHA256 or Argon2id
/// verification).
pub(crate) fn authenticate_server<S: Read + Write>(
    stream: &mut S,
    auth: &ServerAuth,
    max_auth_frame_bytes: usize,
    limiter: &Mutex<RateLimiter>,
    peer: IpAddr,
) -> Result<String, SecureError> {
    let mut tracked: Option<String> = None;
    let result = authenticate_server_inner(
        stream,
        auth,
        max_auth_frame_bytes,
        limiter,
        peer,
        &mut tracked,
    );
    match &result {
        Ok(username) => record_auth_success(limiter, peer, username),
        Err(SecureError::RateLimited { .. }) => {
            // Already locked out by check(); do not extend the lockout.
        }
        Err(_) => record_auth_failure(limiter, peer, tracked.as_deref()),
    }
    result
}

pub(super) fn authenticate_server_inner<S: Read + Write>(
    stream: &mut S,
    auth: &ServerAuth,
    max_auth_frame_bytes: usize,
    limiter: &Mutex<RateLimiter>,
    peer: IpAddr,
    tracked: &mut Option<String>,
) -> Result<String, SecureError> {
    let (method, name, client_nonce, requested_key_id) =
        match read_expected(stream, max_auth_frame_bytes)? {
            AuthFrame::Hello {
                method,
                name,
                client_nonce,
                key_id,
            } => (method, name, client_nonce, key_id),
            other => return Err(unexpected_frame("AuthHello", &other)),
        };
    *tracked = Some(name.clone());

    if !auth.allows(method) {
        let _ = write_auth_frame(stream, &AuthFrame::Reject);
        return Err(SecureError::Auth(AuthError::MethodMismatch {
            expected: auth.expected_label(),
            requested: method.label(),
        }));
    }

    // Check the limiter after the username is known and before any Challenge,
    // HMAC, or Argon2id work. This keeps locked-out peers from costing CPU.
    {
        let now = Instant::now();
        let verdict = lock_limiter(limiter).check(peer, Some(&name), now);
        if let Err(limited) = verdict {
            let _ = write_auth_frame(stream, &AuthFrame::Reject);
            return Err(SecureError::RateLimited {
                retry_after: limited.retry_after,
            });
        }
    }

    let random = SystemRandom::new();
    let server_nonce = random_nonce(&random)?;

    match method {
        AuthMethod::Psk => {
            let Some(psk) = auth.psk_store() else {
                // Unreachable: `allows(Psk)` guarantees a PSK store. Kept as a
                // defensive generic reject rather than a panic.
                let _ = write_auth_frame(stream, &AuthFrame::Reject);
                return Err(SecureError::AuthFailed);
            };
            // Resolve the requested key (0 = current). Unknown users and
            // unknown/retired key ids still receive a plausible resolved key
            // id and one dummy HMAC verification so failure work and response
            // shape do not enumerate users or key versions.
            let resolved = psk.resolve_key(&name, requested_key_id);
            let resolved_key_id = match &resolved {
                Some((id, _)) => *id,
                None if requested_key_id.is_current() => PskKeyId(1),
                None => requested_key_id,
            };
            write_auth_frame(
                stream,
                &AuthFrame::Challenge {
                    key_id: resolved_key_id,
                    server_nonce,
                },
            )
            .map_err(SecureError::Auth)?;

            let mac = match read_expected(stream, max_auth_frame_bytes)? {
                AuthFrame::Response { mac } => mac,
                other => return Err(unexpected_frame("Response", &other)),
            };
            let verification_key = resolved
                .as_ref()
                .map(|(_, secret)| *secret)
                .unwrap_or(&DUMMY_SECRET);
            let verified = verify_client_mac(
                verification_key,
                AuthMethod::Psk,
                resolved_key_id,
                &name,
                &client_nonce,
                &server_nonce,
                &mac,
            )?;
            let accepted = resolved.filter(|_| verified);
            let Some((accepted_key_id, secret)) = accepted else {
                // Best-effort generic reject; the connection is dropped either way.
                let _ = write_auth_frame(stream, &AuthFrame::Reject);
                return Err(SecureError::AuthFailed);
            };

            let server_tag = server_mac(
                secret,
                AuthMethod::Psk,
                accepted_key_id,
                &name,
                &client_nonce,
                &server_nonce,
            )?;
            write_auth_frame(
                stream,
                &AuthFrame::Accept {
                    server_mac: server_tag,
                },
            )
            .map_err(SecureError::Auth)?;
            Ok(name)
        }
        AuthMethod::Password => {
            // Password challenges echo the reserved key id 0.
            write_auth_frame(
                stream,
                &AuthFrame::Challenge {
                    key_id: PskKeyId::CURRENT,
                    server_nonce,
                },
            )
            .map_err(SecureError::Auth)?;
            let password = match read_expected(stream, max_auth_frame_bytes)? {
                AuthFrame::PasswordResponse { password } => password,
                other => return Err(unexpected_frame("PasswordResponse", &other)),
            };
            let Some(store) = auth.password_store() else {
                // Unreachable: `allows(Password)` guarantees a password store.
                let _ = write_auth_frame(stream, &AuthFrame::Reject);
                return Err(SecureError::AuthFailed);
            };
            // One Argon2id verification runs for every known and unknown user
            // (dummy hash for unknown users / out-of-policy lengths).
            if !store.verify_password_bytes(&name, &password) {
                let _ = write_auth_frame(stream, &AuthFrame::Reject);
                return Err(SecureError::AuthFailed);
            }
            // The fresh challenge nonce is echoed so the client can bind the
            // accept to this connection. No reusable secret is sent.
            write_auth_frame(stream, &AuthFrame::PasswordAccept { server_nonce })
                .map_err(SecureError::Auth)?;
            Ok(name)
        }
    }
}
