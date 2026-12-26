//! Username validation, credentials, `ServerAuth` and auth methods.
//!
//! Split out of `auth.rs` in round 107; same code, own module.

use super::*;

/// Check that `username` is 1..=64 bytes of ASCII `[A-Za-z0-9_.-]`.
///
/// Returns [`SecureError::InvalidUsername`] otherwise (empty, too long,
/// non-ASCII, whitespace, control characters or any other punctuation).
pub fn validate_username(username: &str) -> Result<(), SecureError> {
    let bytes = username.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_USERNAME_LEN {
        return Err(SecureError::InvalidUsername);
    }
    let allowed = bytes
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'));
    if allowed {
        Ok(())
    } else {
        Err(SecureError::InvalidUsername)
    }
}

/// Client PSK credentials: a validated username, its 32-byte pre-shared
/// secret, and the key id to request from the server.
///
/// [`AuthCredentials::new`] requests the server's current key (`key_id = 0`,
/// [`PskKeyId::CURRENT`]). [`AuthCredentials::new_with_key_id`] pins the
/// request to one specific key id, which is how a client uses a previous key
/// during a rotation grace period. The server echoes the actual resolved key
/// id in its `Challenge`; the client validates it (`0` accepts any non-zero
/// current id, a non-zero request requires an exact match) and binds that id
/// into the MACs.
///
/// The secret is kept in zeroizing memory, is never exposed through `Debug`
/// or any accessor, and has no `Debug` implementation of its own.
pub struct AuthCredentials {
    pub(super) username: String,
    pub(super) secret: Zeroizing<[u8; AUTH_SECRET_LEN]>,
    pub(super) key_id: PskKeyId,
}

impl AuthCredentials {
    /// Build credentials for `username` (validated with [`validate_username`])
    /// and a 32-byte pre-shared secret, requesting the server's current key
    /// (`key_id = 0`).
    pub fn new(username: &str, secret: [u8; AUTH_SECRET_LEN]) -> Result<Self, SecureError> {
        Self::new_with_key_id(username, secret, PskKeyId::CURRENT)
    }

    /// Build credentials that request one specific key id from the server.
    ///
    /// `key_id` of `0` ([`PskKeyId::CURRENT`]) asks for the server's current
    /// key; a non-zero id asks for exactly that stored key (current or a
    /// previous key kept during a rotation grace period).
    pub fn new_with_key_id(
        username: &str,
        secret: [u8; AUTH_SECRET_LEN],
        key_id: PskKeyId,
    ) -> Result<Self, SecureError> {
        validate_username(username)?;
        Ok(Self {
            username: username.to_owned(),
            secret: Zeroizing::new(secret),
            key_id,
        })
    }

    /// The authenticated username these credentials belong to.
    pub fn username(&self) -> &str {
        &self.username
    }

    /// The key id these credentials request (`0` = the server's current key).
    pub fn key_id(&self) -> PskKeyId {
        self.key_id
    }

    pub(super) fn secret(&self) -> &[u8; AUTH_SECRET_LEN] {
        &self.secret
    }
}

impl fmt::Debug for AuthCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthCredentials")
            .field("username", &self.username)
            .field("key_id", &self.key_id)
            .field("secret", &"<redacted>")
            .finish()
    }
}

/// Server-side authentication configuration: which credential stores are
/// enabled for a [`crate::SecureServer`].
///
/// The stores are held behind `Arc` so a server can snapshot the current
/// configuration cheaply for each connection and swap it atomically with
/// [`crate::SecureServer::replace_auth`]. The server-level rotation methods
/// ([`crate::SecureServer::rotate_psk`], [`crate::SecureServer::retire_psk`],
/// [`crate::SecureServer::set_password`], [`crate::SecureServer::remove_password`])
/// clone the affected store copy-on-write and atomically install the updated
/// snapshot, so in-flight handshakes keep the snapshot they started with.
///
/// `Debug` only prints the redacted store summaries (counts and capacities).
#[derive(Clone, Debug)]
pub enum ServerAuth {
    /// PSK-only: clients must authenticate with the HMAC-SHA256
    /// challenge-response (`AuthHello` method `1`).
    Psk(Arc<AuthStore>),
    /// Password-only: clients must authenticate with Argon2id-verified
    /// passwords (`AuthHello` method `2`).
    Password(Arc<PasswordStore>),
    /// Either method is accepted; the `AuthHello` method byte selects the
    /// store and the rest of the handshake. A method that is enabled here can
    /// never fall back to the other store.
    PskOrPassword {
        /// Store used for PSK handshakes.
        psk: Arc<AuthStore>,
        /// Store used for password handshakes.
        password: Arc<PasswordStore>,
    },
}

impl ServerAuth {
    /// PSK-only authentication backed by `store`.
    pub fn psk(store: AuthStore) -> Self {
        Self::Psk(Arc::new(store))
    }

    /// Password-only authentication backed by `store`.
    pub fn password(store: PasswordStore) -> Self {
        Self::Password(Arc::new(store))
    }

    /// Accept both PSK and password authentication, each against its own
    /// store.
    pub fn psk_or_password(psk: AuthStore, password: PasswordStore) -> Self {
        Self::PskOrPassword {
            psk: Arc::new(psk),
            password: Arc::new(password),
        }
    }

    pub(super) fn allows(&self, method: AuthMethod) -> bool {
        matches!(
            (self, method),
            (Self::Psk(_), AuthMethod::Psk)
                | (Self::Password(_), AuthMethod::Password)
                | (Self::PskOrPassword { .. }, _)
        )
    }

    pub(super) fn expected_label(&self) -> &'static str {
        match self {
            Self::Psk(_) => "Psk",
            Self::Password(_) => "Password",
            Self::PskOrPassword { .. } => "Psk or Password",
        }
    }

    pub(crate) fn psk_store(&self) -> Option<&AuthStore> {
        match self {
            Self::Psk(store) => Some(store),
            Self::PskOrPassword { psk, .. } => Some(psk),
            Self::Password(_) => None,
        }
    }

    pub(crate) fn password_store(&self) -> Option<&PasswordStore> {
        match self {
            Self::Password(store) => Some(store),
            Self::PskOrPassword { password, .. } => Some(password),
            Self::Psk(_) => None,
        }
    }
}

impl From<AuthStore> for ServerAuth {
    fn from(store: AuthStore) -> Self {
        Self::psk(store)
    }
}

impl From<PasswordStore> for ServerAuth {
    fn from(store: PasswordStore) -> Self {
        Self::password(store)
    }
}

/// Authentication method selected by `AuthHello`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AuthMethod {
    Psk,
    Password,
}

impl AuthMethod {
    pub(super) fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            METHOD_PSK => Some(Self::Psk),
            METHOD_PASSWORD => Some(Self::Password),
            _ => None,
        }
    }

    pub(super) fn byte(self) -> u8 {
        match self {
            Self::Psk => METHOD_PSK,
            Self::Password => METHOD_PASSWORD,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Psk => "Psk",
            Self::Password => "Password",
        }
    }
}
