//! `tests` for `auth.rs`, split out in round 106: same tests,
//! same module path, the production file stays readable.
use super::*;
use crate::password::{PasswordHasherConfig, PasswordPolicy};
use crate::rate_limit::RateLimitConfig;
use std::net::Ipv4Addr;
use std::time::Duration;
const SECRET_A: [u8; AUTH_SECRET_LEN] = [0x11; AUTH_SECRET_LEN];
const SECRET_B: [u8; AUTH_SECRET_LEN] = [0x22; AUTH_SECRET_LEN];
struct MockStream {
    input: io::Cursor<Vec<u8>>,
    output: Vec<u8>,
}
impl MockStream {
    fn new(input: Vec<u8>) -> Self {
        Self {
            input: io::Cursor::new(input),
            output: Vec::new(),
        }
    }

    fn frames(&self) -> Vec<AuthFrame> {
        let mut cursor = io::Cursor::new(self.output.clone());
        let mut frames = Vec::new();
        while let Some(frame) =
            read_auth_frame(&mut cursor, MAX_AUTH_FRAME_BYTES).expect("output frame parses")
        {
            frames.push(frame);
        }
        frames
    }
}
impl Read for MockStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.input.read(buf)
    }
}
impl Write for MockStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.output.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn encode(frame: &AuthFrame) -> Vec<u8> {
    encode_auth_frame(frame).to_vec()
}
fn raw_frame(kind: u8, version: u8, payload: &[u8]) -> Vec<u8> {
    let mut body = vec![kind, version];
    body.extend_from_slice(payload);
    let mut out = Vec::new();
    out.extend_from_slice(&(body.len() as u16).to_le_bytes());
    out.extend_from_slice(&body);
    out
}
fn hello_payload_with_key_id(
    method: u8,
    name: &[u8],
    nonce: &[u8; NONCE_LEN],
    key_id: PskKeyId,
) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.push(method);
    payload.push(name.len() as u8);
    payload.extend_from_slice(name);
    payload.extend_from_slice(nonce);
    payload.extend_from_slice(&key_id.0.to_le_bytes());
    payload
}
fn hello_payload(method: u8, name: &[u8], nonce: &[u8; NONCE_LEN]) -> Vec<u8> {
    hello_payload_with_key_id(method, name, nonce, PskKeyId::CURRENT)
}
fn nonce(seed: u8) -> [u8; NONCE_LEN] {
    [seed; NONCE_LEN]
}
fn test_peer() -> IpAddr {
    IpAddr::V4(Ipv4Addr::LOCALHOST)
}
fn test_limiter() -> Mutex<RateLimiter> {
    Mutex::new(RateLimiter::new(RateLimitConfig::default()).expect("default rate limit config"))
}
fn test_limiter_high() -> Mutex<RateLimiter> {
    let config = RateLimitConfig {
        max_failures: 100_000,
        ..RateLimitConfig::default()
    };
    Mutex::new(RateLimiter::new(config).expect("high rate limit config"))
}
fn psk_auth(entries: &[(&str, [u8; AUTH_SECRET_LEN])]) -> ServerAuth {
    let mut store = AuthStore::new();
    for (name, secret) in entries {
        store.insert(name, *secret).expect("insert user");
    }
    ServerAuth::psk(store)
}
fn test_password_policy() -> PasswordPolicy {
    PasswordPolicy {
        min_bytes: 8,
        max_bytes: 128,
        hasher: PasswordHasherConfig::new(8, 1, 1),
    }
}
fn password_auth(entries: &[(&str, &str)]) -> ServerAuth {
    let mut store = PasswordStore::with_policy(test_password_policy()).expect("store");
    for (name, password) in entries {
        store.set_password(name, password).expect("set password");
    }
    ServerAuth::password(store)
}
fn run_server(
    stream: &mut MockStream,
    auth: &ServerAuth,
    limiter: &Mutex<RateLimiter>,
) -> Result<String, SecureError> {
    authenticate_server(stream, auth, MAX_AUTH_FRAME_BYTES, limiter, test_peer())
}

// The tests below live in `tests/*.rs`; `include!` keeps them in this module.
include!("tests/frames.rs");
include!("tests/hello.rs");
include!("tests/mac.rs");
include!("tests/store.rs");
include!("tests/client.rs");
include!("tests/server_flow.rs");
include!("tests/server_password.rs");
include!("tests/server_edge.rs");
