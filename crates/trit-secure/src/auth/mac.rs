//! Auth context, MAC computation and verification helpers.
//!
//! Split out of `auth.rs` in round 107; same code, own module.

use super::*;

pub(super) fn auth_context(
    method: AuthMethod,
    key_id: PskKeyId,
    name: &str,
    client_nonce: &[u8; NONCE_LEN],
    server_nonce: &[u8; NONCE_LEN],
) -> Result<Vec<u8>, SecureError> {
    let name_bytes = name.as_bytes();
    let name_len = u16::try_from(name_bytes.len()).map_err(|_| SecureError::InvalidUsername)?;
    let mut context = Vec::with_capacity(1 + KEY_ID_LEN + 2 + name_bytes.len() + NONCE_LEN * 2);
    context.push(method.byte());
    context.extend_from_slice(&key_id.0.to_le_bytes());
    context.extend_from_slice(&name_len.to_le_bytes());
    context.extend_from_slice(name_bytes);
    context.extend_from_slice(client_nonce);
    context.extend_from_slice(server_nonce);
    Ok(context)
}

pub(super) fn compute_mac(
    secret: &[u8; AUTH_SECRET_LEN],
    domain: &[u8],
    context: &[u8],
) -> Result<[u8; MAC_LEN], SecureError> {
    let mut mac = HmacSha256::new_from_slice(secret)
        .map_err(|_| SecureError::Crypto("HMAC key setup failed".to_owned()))?;
    mac.update(domain);
    mac.update(context);
    let tag = mac.finalize().into_bytes();
    let mut out = [0u8; MAC_LEN];
    out.copy_from_slice(&tag);
    Ok(out)
}

pub(super) fn verify_tag(
    secret: &[u8; AUTH_SECRET_LEN],
    domain: &[u8],
    context: &[u8],
    provided: &[u8; MAC_LEN],
) -> Result<bool, SecureError> {
    let mut mac = HmacSha256::new_from_slice(secret)
        .map_err(|_| SecureError::Crypto("HMAC key setup failed".to_owned()))?;
    mac.update(domain);
    mac.update(context);
    // `verify_slice` compares the tag in constant time via `subtle`.
    Ok(mac.verify_slice(provided).is_ok())
}

/// Client proof: `HMAC-SHA256(secret, "TRIT-AUTH-V3" || context)` where the
/// context binds the method byte, resolved key id, name, and both nonces.
pub(crate) fn client_mac(
    secret: &[u8; AUTH_SECRET_LEN],
    method: AuthMethod,
    key_id: PskKeyId,
    name: &str,
    client_nonce: &[u8; NONCE_LEN],
    server_nonce: &[u8; NONCE_LEN],
) -> Result<[u8; MAC_LEN], SecureError> {
    let context = auth_context(method, key_id, name, client_nonce, server_nonce)?;
    compute_mac(secret, CLIENT_MAC_DOMAIN, &context)
}

/// Server confirmation: `HMAC-SHA256(secret, "TRIT-AUTH-ACCEPT-V3" || context)`
/// with the same context binding.
pub(crate) fn server_mac(
    secret: &[u8; AUTH_SECRET_LEN],
    method: AuthMethod,
    key_id: PskKeyId,
    name: &str,
    client_nonce: &[u8; NONCE_LEN],
    server_nonce: &[u8; NONCE_LEN],
) -> Result<[u8; MAC_LEN], SecureError> {
    let context = auth_context(method, key_id, name, client_nonce, server_nonce)?;
    compute_mac(secret, SERVER_MAC_DOMAIN, &context)
}

pub(super) fn verify_client_mac(
    secret: &[u8; AUTH_SECRET_LEN],
    method: AuthMethod,
    key_id: PskKeyId,
    name: &str,
    client_nonce: &[u8; NONCE_LEN],
    server_nonce: &[u8; NONCE_LEN],
    provided: &[u8; MAC_LEN],
) -> Result<bool, SecureError> {
    let context = auth_context(method, key_id, name, client_nonce, server_nonce)?;
    verify_tag(secret, CLIENT_MAC_DOMAIN, &context, provided)
}

pub(super) fn verify_server_mac(
    secret: &[u8; AUTH_SECRET_LEN],
    method: AuthMethod,
    key_id: PskKeyId,
    name: &str,
    client_nonce: &[u8; NONCE_LEN],
    server_nonce: &[u8; NONCE_LEN],
    provided: &[u8; MAC_LEN],
) -> Result<bool, SecureError> {
    let context = auth_context(method, key_id, name, client_nonce, server_nonce)?;
    verify_tag(secret, SERVER_MAC_DOMAIN, &context, provided)
}

pub(super) fn random_nonce(random: &SystemRandom) -> Result<[u8; NONCE_LEN], SecureError> {
    let mut nonce = [0u8; NONCE_LEN];
    random
        .fill(&mut nonce)
        .map_err(|_| SecureError::Crypto("system random source failed".to_owned()))?;
    if is_zero_nonce(&nonce) {
        return Err(SecureError::Crypto(
            "system random source returned an all-zero nonce".to_owned(),
        ));
    }
    Ok(nonce)
}
