//! TLS plumbing: provider, PEM parsing, certificate digests and rustls config builders.
//!
//! Split out of `transport.rs` in round 107; same code, own module.

use super::*;

/// The ring-backed rustls provider, built explicitly instead of relying on a
/// process-global default. (`ring::default_provider` carries a deprecation
/// note about post-quantum algorithms; this crate pins the ring provider on
/// purpose and does not enable any experimental or PQ features.)
#[allow(deprecated)]
pub(super) fn ring_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

pub(super) fn tls_config_error(context: &str) -> impl FnOnce(rustls::Error) -> SecureError + '_ {
    move |error| SecureError::Tls(format!("{context}: {error}"))
}

pub(super) fn parse_pem_items(pem: &str) -> Result<Vec<rustls_pemfile::Item>, SecureError> {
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

pub(super) fn parse_certificates(
    pem: &str,
    what: &str,
) -> Result<Vec<CertificateDer<'static>>, SecureError> {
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

pub(super) fn parse_private_key(pem: &str) -> Result<PrivateKeyDer<'static>, SecureError> {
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

pub(super) fn configure_io(tcp: &TcpStream, io_timeout: Duration) -> Result<(), SecureError> {
    tcp.set_read_timeout(Some(io_timeout))?;
    tcp.set_write_timeout(Some(io_timeout))?;
    Ok(())
}

/// Lowercase hex SHA-256 of a DER-encoded certificate.
pub(super) fn certificate_sha256(cert: &CertificateDer<'_>) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(cert.as_ref());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

pub(super) fn build_client_root_store(pem: &str, what: &str) -> Result<RootCertStore, SecureError> {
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

pub(super) fn build_client_tls_config(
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

pub(super) fn build_server_tls_config(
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
