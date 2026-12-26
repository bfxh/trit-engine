//! Auth wire constants, `AuthFrame` and its encode / parse / read / write helpers.
//!
//! Split out of `auth.rs` in round 107; same code, own module.

use super::*;

/// Maximum username length in bytes.
pub const MAX_USERNAME_LEN: usize = 64;

/// Size of a pre-shared secret in bytes.
pub const AUTH_SECRET_LEN: usize = 32;

/// Default maximum number of users held by an [`AuthStore`] or
/// [`PasswordStore`].
pub const DEFAULT_MAX_USERS: usize = 1024;

/// Default maximum number of PSK keys kept per user (the current key plus up
/// to three previous keys during a grace period).
pub const MAX_PSK_KEYS_PER_USER: usize = 4;

/// Smallest accepted `max_auth_frame_bytes`: enough for an AuthHello carrying
/// a 64-byte username, its method byte, a 32-byte nonce, and a 4-byte key id.
pub const MIN_AUTH_FRAME_BYTES: usize =
    LENGTH_PREFIX_LEN + 4 + MAX_USERNAME_LEN + NONCE_LEN + KEY_ID_LEN;

/// Hard upper bound for `max_auth_frame_bytes`.
pub const MAX_AUTH_FRAME_BYTES: usize = 512;

pub(super) const LENGTH_PREFIX_LEN: usize = 2;

pub(super) const NONCE_LEN: usize = 32;

pub(super) const MAC_LEN: usize = 32;

pub(super) const KEY_ID_LEN: usize = 4;

pub(super) const AUTH_VERSION: u8 = 3;

pub(super) const METHOD_PSK: u8 = 1;

pub(super) const METHOD_PASSWORD: u8 = 2;

pub(super) const KIND_HELLO: u8 = 1;

pub(super) const KIND_CHALLENGE: u8 = 2;

pub(super) const KIND_RESPONSE: u8 = 3;

pub(super) const KIND_ACCEPT: u8 = 4;

pub(super) const KIND_REJECT: u8 = 5;

pub(super) const KIND_PASSWORD_RESPONSE: u8 = 6;

pub(super) const KIND_PASSWORD_ACCEPT: u8 = 7;

pub(super) const AUTH_REJECT_GENERIC: u8 = 1;

pub(super) const PASSWORD_ACCEPT_OK: u8 = 1;

pub(super) const CLIENT_MAC_DOMAIN: &[u8] = b"TRIT-AUTH-V3";

pub(super) const SERVER_MAC_DOMAIN: &[u8] = b"TRIT-AUTH-ACCEPT-V3";

/// Placeholder key used to keep the server's HMAC work identical for unknown
/// users; verification with it never authenticates a peer.
pub(super) static DUMMY_SECRET: [u8; AUTH_SECRET_LEN] = [0u8; AUTH_SECRET_LEN];

pub(super) type HmacSha256 = Hmac<Sha256>;

/// One decoded authentication frame.
///
/// `PasswordResponse` holds the password bytes in a zeroizing buffer; its
/// `Debug` output is redacted and never shows the password.
#[derive(Clone)]
pub(crate) enum AuthFrame {
    Hello {
        method: AuthMethod,
        name: String,
        client_nonce: [u8; NONCE_LEN],
        key_id: PskKeyId,
    },
    Challenge {
        key_id: PskKeyId,
        server_nonce: [u8; NONCE_LEN],
    },
    Response {
        mac: [u8; MAC_LEN],
    },
    Accept {
        server_mac: [u8; MAC_LEN],
    },
    Reject,
    PasswordResponse {
        password: Zeroizing<Vec<u8>>,
    },
    PasswordAccept {
        server_nonce: [u8; NONCE_LEN],
    },
}

impl PartialEq for AuthFrame {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Hello {
                    method: m1,
                    name: n1,
                    client_nonce: c1,
                    key_id: k1,
                },
                Self::Hello {
                    method: m2,
                    name: n2,
                    client_nonce: c2,
                    key_id: k2,
                },
            ) => m1 == m2 && n1 == n2 && c1 == c2 && k1 == k2,
            (
                Self::Challenge {
                    key_id: k1,
                    server_nonce: a,
                },
                Self::Challenge {
                    key_id: k2,
                    server_nonce: b,
                },
            ) => k1 == k2 && a == b,
            (Self::Response { mac: a }, Self::Response { mac: b }) => a == b,
            (Self::Accept { server_mac: a }, Self::Accept { server_mac: b }) => a == b,
            (Self::Reject, Self::Reject) => true,
            (Self::PasswordResponse { password: a }, Self::PasswordResponse { password: b }) => {
                a.as_slice() == b.as_slice()
            }
            (
                Self::PasswordAccept { server_nonce: a },
                Self::PasswordAccept { server_nonce: b },
            ) => a == b,
            _ => false,
        }
    }
}

impl fmt::Debug for AuthFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hello {
                method,
                name,
                client_nonce,
                key_id,
            } => f
                .debug_struct("Hello")
                .field("method", method)
                .field("name", name)
                .field("client_nonce_len", &client_nonce.len())
                .field("key_id", key_id)
                .finish(),
            Self::Challenge {
                key_id,
                server_nonce,
            } => f
                .debug_struct("Challenge")
                .field("key_id", key_id)
                .field("server_nonce_len", &server_nonce.len())
                .finish(),
            Self::Response { mac } => f
                .debug_struct("Response")
                .field("mac_len", &mac.len())
                .finish(),
            Self::Accept { server_mac } => f
                .debug_struct("Accept")
                .field("server_mac_len", &server_mac.len())
                .finish(),
            Self::Reject => f.write_str("Reject"),
            Self::PasswordResponse { password } => f
                .debug_struct("PasswordResponse")
                .field("password", &"<redacted>")
                .field("len", &password.len())
                .finish(),
            Self::PasswordAccept { server_nonce } => f
                .debug_struct("PasswordAccept")
                .field("server_nonce_len", &server_nonce.len())
                .finish(),
        }
    }
}

impl AuthFrame {
    pub(super) fn kind(&self) -> u8 {
        match self {
            Self::Hello { .. } => KIND_HELLO,
            Self::Challenge { .. } => KIND_CHALLENGE,
            Self::Response { .. } => KIND_RESPONSE,
            Self::Accept { .. } => KIND_ACCEPT,
            Self::Reject => KIND_REJECT,
            Self::PasswordResponse { .. } => KIND_PASSWORD_RESPONSE,
            Self::PasswordAccept { .. } => KIND_PASSWORD_ACCEPT,
        }
    }

    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::Hello { .. } => "AuthHello",
            Self::Challenge { .. } => "Challenge",
            Self::Response { .. } => "Response",
            Self::Accept { .. } => "Accept",
            Self::Reject => "AuthReject",
            Self::PasswordResponse { .. } => "PasswordResponse",
            Self::PasswordAccept { .. } => "PasswordAccept",
        }
    }
}

pub(super) fn is_zero_nonce(nonce: &[u8; NONCE_LEN]) -> bool {
    nonce.iter().all(|&byte| byte == 0)
}

/// Encode a complete authentication frame (length prefix included).
///
/// The returned buffer is zeroized on drop so password frames do not leave
/// plaintext copies behind. Inputs built by the handshake are always valid;
/// the encoder is total so even a hand-built invalid frame cannot panic.
pub(crate) fn encode_auth_frame(frame: &AuthFrame) -> Zeroizing<Vec<u8>> {
    let mut body = Zeroizing::new(Vec::new());
    body.push(frame.kind());
    body.push(AUTH_VERSION);
    match frame {
        AuthFrame::Hello {
            method,
            name,
            client_nonce,
            key_id,
        } => {
            let name_bytes = name.as_bytes();
            body.push(method.byte());
            body.push(u8::try_from(name_bytes.len()).unwrap_or(u8::MAX));
            body.extend_from_slice(name_bytes);
            body.extend_from_slice(client_nonce);
            body.extend_from_slice(&key_id.0.to_le_bytes());
        }
        AuthFrame::Challenge {
            key_id,
            server_nonce,
        } => {
            body.extend_from_slice(&key_id.0.to_le_bytes());
            body.extend_from_slice(server_nonce);
        }
        AuthFrame::Response { mac } => body.extend_from_slice(mac),
        AuthFrame::Accept { server_mac } => body.extend_from_slice(server_mac),
        AuthFrame::Reject => body.push(AUTH_REJECT_GENERIC),
        AuthFrame::PasswordResponse { password } => body.extend_from_slice(password.as_slice()),
        AuthFrame::PasswordAccept { server_nonce } => {
            body.push(PASSWORD_ACCEPT_OK);
            body.extend_from_slice(server_nonce);
        }
    }
    let body_len = u16::try_from(body.len()).unwrap_or(u16::MAX);
    let mut out = Zeroizing::new(Vec::with_capacity(LENGTH_PREFIX_LEN + body.len()));
    out.extend_from_slice(&body_len.to_le_bytes());
    out.extend_from_slice(&body);
    out
}

pub(super) fn parse_auth_body(body: &[u8]) -> Result<AuthFrame, AuthError> {
    if body.len() < 2 {
        return Err(AuthError::Truncated);
    }
    let kind = body[0];
    let version = body[1];
    if version != AUTH_VERSION {
        return Err(AuthError::UnsupportedVersion { found: version });
    }
    let payload = &body[2..];
    match kind {
        KIND_HELLO => {
            if payload.len() < 2 {
                return Err(AuthError::Truncated);
            }
            let method = AuthMethod::from_byte(payload[0])
                .ok_or(AuthError::UnknownMethod { method: payload[0] })?;
            let name_len = usize::from(payload[1]);
            if name_len == 0 || name_len > MAX_USERNAME_LEN {
                return Err(AuthError::InvalidName);
            }
            let rest = &payload[2..];
            let needed = name_len + NONCE_LEN + KEY_ID_LEN;
            if rest.len() < needed {
                return Err(AuthError::Truncated);
            }
            if rest.len() > needed {
                return Err(AuthError::TrailingBytes {
                    extra: rest.len() - needed,
                });
            }
            let name =
                std::str::from_utf8(&rest[..name_len]).map_err(|_| AuthError::InvalidName)?;
            validate_username(name).map_err(|_| AuthError::InvalidName)?;
            let mut client_nonce = [0u8; NONCE_LEN];
            client_nonce.copy_from_slice(&rest[name_len..name_len + NONCE_LEN]);
            if is_zero_nonce(&client_nonce) {
                return Err(AuthError::InvalidNonce);
            }
            let key_offset = name_len + NONCE_LEN;
            let key_id = PskKeyId(u32::from_le_bytes([
                rest[key_offset],
                rest[key_offset + 1],
                rest[key_offset + 2],
                rest[key_offset + 3],
            ]));
            // Password hellos never select a PSK key; a non-zero selector is
            // a malformed frame rather than something ignored.
            if method == AuthMethod::Password && !key_id.is_current() {
                return Err(AuthError::MalformedFrame);
            }
            Ok(AuthFrame::Hello {
                method,
                name: name.to_owned(),
                client_nonce,
                key_id,
            })
        }
        KIND_CHALLENGE => {
            let needed = KEY_ID_LEN + NONCE_LEN;
            if payload.len() < needed {
                return Err(AuthError::Truncated);
            }
            if payload.len() > needed {
                return Err(AuthError::TrailingBytes {
                    extra: payload.len() - needed,
                });
            }
            let key_id = PskKeyId(u32::from_le_bytes([
                payload[0], payload[1], payload[2], payload[3],
            ]));
            let mut server_nonce = [0u8; NONCE_LEN];
            server_nonce.copy_from_slice(&payload[KEY_ID_LEN..needed]);
            if is_zero_nonce(&server_nonce) {
                return Err(AuthError::InvalidNonce);
            }
            Ok(AuthFrame::Challenge {
                key_id,
                server_nonce,
            })
        }
        KIND_RESPONSE => Ok(AuthFrame::Response {
            mac: parse_mac(payload)?,
        }),
        KIND_ACCEPT => Ok(AuthFrame::Accept {
            server_mac: parse_mac(payload)?,
        }),
        KIND_REJECT => {
            if payload.is_empty() {
                return Err(AuthError::Truncated);
            }
            if payload.len() > 1 {
                return Err(AuthError::TrailingBytes {
                    extra: payload.len() - 1,
                });
            }
            if payload[0] != AUTH_REJECT_GENERIC {
                return Err(AuthError::MalformedFrame);
            }
            Ok(AuthFrame::Reject)
        }
        KIND_PASSWORD_RESPONSE => {
            if payload.is_empty() {
                return Err(AuthError::Truncated);
            }
            if payload.len() > MAX_PASSWORD_BYTES {
                return Err(AuthError::InvalidPassword);
            }
            std::str::from_utf8(payload).map_err(|_| AuthError::InvalidPassword)?;
            Ok(AuthFrame::PasswordResponse {
                password: Zeroizing::new(payload.to_vec()),
            })
        }
        KIND_PASSWORD_ACCEPT => {
            let needed = 1 + NONCE_LEN;
            if payload.len() < needed {
                return Err(AuthError::Truncated);
            }
            if payload.len() > needed {
                return Err(AuthError::TrailingBytes {
                    extra: payload.len() - needed,
                });
            }
            if payload[0] != PASSWORD_ACCEPT_OK {
                return Err(AuthError::MalformedFrame);
            }
            let mut server_nonce = [0u8; NONCE_LEN];
            server_nonce.copy_from_slice(&payload[1..needed]);
            if is_zero_nonce(&server_nonce) {
                return Err(AuthError::InvalidNonce);
            }
            Ok(AuthFrame::PasswordAccept { server_nonce })
        }
        _ => Err(AuthError::InvalidKind { kind }),
    }
}

pub(super) fn parse_mac(payload: &[u8]) -> Result<[u8; MAC_LEN], AuthError> {
    if payload.len() < MAC_LEN {
        return Err(AuthError::Truncated);
    }
    if payload.len() > MAC_LEN {
        return Err(AuthError::TrailingBytes {
            extra: payload.len() - MAC_LEN,
        });
    }
    let mut mac = [0u8; MAC_LEN];
    mac.copy_from_slice(payload);
    Ok(mac)
}

/// Decode exactly one authentication frame from a complete byte slice.
///
/// The checked length covers the length prefix. A declared frame over
/// `max_frame_bytes` is rejected before anything else is inspected; trailing
/// bytes after the declared frame are rejected.
#[cfg(test)]
pub(crate) fn decode_auth_frame(
    bytes: &[u8],
    max_frame_bytes: usize,
) -> Result<AuthFrame, AuthError> {
    if bytes.len() < LENGTH_PREFIX_LEN {
        return Err(AuthError::Truncated);
    }
    let body_len = usize::from(u16::from_le_bytes([bytes[0], bytes[1]]));
    let total = LENGTH_PREFIX_LEN + body_len;
    if total > max_frame_bytes {
        return Err(AuthError::FrameTooLarge {
            len: total,
            limit: max_frame_bytes,
        });
    }
    if bytes.len() < total {
        return Err(AuthError::Truncated);
    }
    if bytes.len() > total {
        return Err(AuthError::TrailingBytes {
            extra: bytes.len() - total,
        });
    }
    parse_auth_body(&bytes[LENGTH_PREFIX_LEN..total])
}

/// Read one length-prefixed authentication frame from `reader`.
///
/// `Ok(None)` means a clean EOF exactly at a frame boundary. The declared body
/// length is validated against `max_frame_bytes` before the body buffer is
/// allocated. Clean EOF is only reported before the first byte of a frame;
/// EOF inside the prefix or body is [`AuthError::Truncated`].
pub(crate) fn read_auth_frame<R: Read>(
    reader: &mut R,
    max_frame_bytes: usize,
) -> Result<Option<AuthFrame>, AuthError> {
    let mut prefix = [0u8; LENGTH_PREFIX_LEN];
    let mut filled = 0;
    while filled < LENGTH_PREFIX_LEN {
        match reader.read(&mut prefix[filled..]) {
            Ok(0) => {
                return if filled == 0 {
                    Ok(None)
                } else {
                    Err(AuthError::Truncated)
                };
            }
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(AuthError::Io(error)),
        }
    }
    let body_len = usize::from(u16::from_le_bytes(prefix));
    let total = LENGTH_PREFIX_LEN + body_len;
    if total > max_frame_bytes {
        return Err(AuthError::FrameTooLarge {
            len: total,
            limit: max_frame_bytes,
        });
    }
    let mut body = Zeroizing::new(vec![0u8; body_len]);
    let mut filled = 0;
    while filled < body_len {
        match reader.read(&mut body[filled..]) {
            Ok(0) => return Err(AuthError::Truncated),
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(AuthError::Io(error)),
        }
    }
    parse_auth_body(body.as_slice()).map(Some)
}

/// Encode one authentication frame, write all of it, and flush.
pub(crate) fn write_auth_frame<W: Write>(
    writer: &mut W,
    frame: &AuthFrame,
) -> Result<(), AuthError> {
    let bytes = encode_auth_frame(frame);
    writer.write_all(bytes.as_slice()).map_err(AuthError::Io)?;
    writer.flush().map_err(AuthError::Io)?;
    Ok(())
}
