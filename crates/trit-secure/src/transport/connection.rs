//! `SecureConnection`, stream enum, link frame I/O and its trait impls.
//!
//! Split out of `transport.rs` in round 107; same code, own module.

use super::*;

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
    pub(super) stream: SecureStream,
    pub(super) peer_identity: String,
    pub(super) peer_cert_sha256: Option<String>,
    pub(super) limits: Limits,
}

pub(super) enum SecureStream {
    Client(StreamOwned<ClientConnection, TcpStream>),
    Server(StreamOwned<ServerConnection, TcpStream>),
}

impl SecureStream {
    pub(super) fn send_message(&mut self, message: &Message) -> Result<(), SecureError> {
        match self {
            Self::Client(stream) => write_link_frame(stream, message),
            Self::Server(stream) => write_link_frame(stream, message),
        }
    }

    pub(super) fn recv_message(&mut self, limits: &Limits) -> Result<Option<Message>, SecureError> {
        match self {
            Self::Client(stream) => read_link_frame(stream, limits),
            Self::Server(stream) => read_link_frame(stream, limits),
        }
    }

    pub(super) fn close_notify(&mut self) {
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

pub(super) fn write_link_frame<W: Write>(
    stream: &mut W,
    message: &Message,
) -> Result<(), SecureError> {
    // `write_frame` performs `write_all` of the encoded frame without flushing.
    trit_link::write_frame(stream, message).map_err(SecureError::from)?;
    stream.flush().map_err(classify_io)?;
    Ok(())
}

pub(super) fn read_link_frame<R: Read>(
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
    pub(super) fn new(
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
