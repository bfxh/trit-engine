//! Server/client identities and the deadline-bounded stream wrapper.
//!
//! Split out of `transport.rs` in round 107; same code, own module.

use super::*;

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
    pub(super) cert_chain: Vec<CertificateDer<'static>>,
    pub(super) key: Zeroizing<PrivateKeyDer<'static>>,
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
    pub(super) cert_chain: Vec<CertificateDer<'static>>,
    pub(super) key: Zeroizing<PrivateKeyDer<'static>>,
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
pub(super) struct DeadlineStream {
    pub(super) tcp: TcpStream,
    pub(super) deadline: Instant,
}

impl DeadlineStream {
    pub(super) fn new(tcp: TcpStream, deadline: Instant) -> Self {
        Self { tcp, deadline }
    }

    pub(super) fn into_inner(self) -> TcpStream {
        self.tcp
    }

    pub(super) fn arm(&self) -> io::Result<()> {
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

    pub(super) fn map_timeout(error: io::Error) -> io::Error {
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
