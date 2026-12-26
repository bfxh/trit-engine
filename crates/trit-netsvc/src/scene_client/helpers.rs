//! Small free helpers: client-data sending, UDP offer start, correction decay, deadlines, error mapping.
//!
//! Split out of `scene_client.rs` in round 107; same code, own module.

use super::*;

/// Sends one client data message (`Input` / `Ack`) over the reliable UDP data
/// plane when it is active, falling back to TLS on a UDP transport failure and
/// telling the server to disable UDP (`UdpDisable`) over TLS.
pub(super) fn send_client_data(
    connection: &mut SecureConnection,
    udp: &mut Option<ClientUdp>,
    session: SceneSessionToken,
    message: &ClientMessage,
) -> Result<(), SceneNetError> {
    if let Some(state) = udp.as_mut() {
        if state.is_active() {
            match state.send_message(session, message) {
                Ok(()) => return Ok(()),
                Err(error @ (SceneNetError::Wire(_) | SceneNetError::Config(_))) => {
                    return Err(error);
                }
                Err(_) => {
                    let _ = state.suspend();
                    if let Ok(frame) = encode_client_message(&ClientMessage::UdpDisable, session) {
                        let _ = send_scene_bytes(connection, &frame);
                    }
                }
            }
        }
    }
    send_client_message(connection, message, session)
}

/// Binds/establishes the UDP transport when needed and sends `UdpOffer` on TLS.
pub(super) fn start_udp_offer_inner(
    udp: &mut Option<ClientUdp>,
    connection: &mut SecureConnection,
    session: SceneSessionToken,
) -> Result<(), SceneNetError> {
    let Some(state) = udp.as_mut() else {
        return Ok(());
    };
    if state.is_offered() || state.is_active() {
        return Ok(());
    }
    let Some(addr) = state.prepare_offer()? else {
        return Ok(());
    };
    let frame = encode_client_message(&ClientMessage::UdpOffer { addr }, session)?;
    send_scene_bytes(connection, &frame)
}

/// Halves each correction component once toward zero.
pub(super) fn decay_correction_value(correction: &mut [i64; 3]) -> [i64; 3] {
    for value in correction.iter_mut() {
        *value /= 2;
    }
    *correction
}

/// Deadline for one join or reconnect exchange.
pub(super) fn join_deadline(budget: Duration) -> Result<Instant, SceneNetError> {
    Instant::now()
        .checked_add(budget)
        .ok_or_else(|| SceneNetError::Config("connect_timeout is too large".to_owned()))
}

/// Maps a secure-layer error of a connect/reconnect exchange into the scene
/// error type: rejected credentials become [`SceneNetError::Auth`], socket
/// timeouts become [`SceneNetError::Timeout`], everything else stays wrapped.
pub(super) fn secure_to_scene_error(error: SecureError) -> SceneNetError {
    match error {
        SecureError::AuthFailed => {
            SceneNetError::Auth("server rejected the credentials".to_owned())
        }
        SecureError::Io(inner) if is_timeout_io(&inner) => SceneNetError::Timeout,
        other => SceneNetError::Secure(other),
    }
}
