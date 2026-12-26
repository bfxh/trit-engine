//! Free helpers: join-name validation, prediction resolution, deadlines, join sending, error mapping.
//!
//! Split out of `client.rs` in round 107; same code, own module.

use super::*;

/// Validate the join display name against the link bound before connecting.
pub(super) fn validate_join_name(join_name: &str) -> Result<(), NetServiceError> {
    if join_name.len() > MAX_NAME_BYTES {
        return Err(NetServiceError::Config(format!(
            "join_name is {} bytes, limit is {MAX_NAME_BYTES}",
            join_name.len()
        )));
    }
    Ok(())
}

/// Resolve the prediction configuration: explicit value or derived from the
/// default link server configuration.
pub(super) fn resolve_prediction(
    config: &ClientServiceConfig,
) -> Result<PredictionConfig, NetServiceError> {
    match config.prediction {
        Some(prediction) => {
            prediction.validate()?;
            Ok(prediction)
        }
        None => Ok(PredictionConfig::from_server_config(
            &ServerConfig::default(),
        )?),
    }
}

/// Deadline for one join or reconnect exchange.
pub(super) fn join_deadline(budget: Duration) -> Result<Instant, NetServiceError> {
    Instant::now()
        .checked_add(budget)
        .ok_or_else(|| NetServiceError::Config("connect_timeout is too large".to_owned()))
}

/// Send the greeting and join request for `join_name`.
pub(super) fn send_join(
    connection: &mut SecureConnection,
    join_name: &str,
) -> Result<(), NetServiceError> {
    connection
        .send_message(&Message::Hello(Hello {
            name: join_name.to_owned(),
        }))
        .map_err(secure_to_error)?;
    connection
        .send_message(&Message::Join(Join {
            client: ClientId::NONE,
            name: join_name.to_owned(),
        }))
        .map_err(secure_to_error)?;
    Ok(())
}

/// Map a secure-layer error of a connect/reconnect exchange into the service
/// error type: rejected credentials become [`NetServiceError::Auth`], socket
/// timeouts become [`NetServiceError::Timeout`], everything else stays
/// wrapped.
pub(super) fn secure_to_error(error: SecureError) -> NetServiceError {
    match error {
        SecureError::AuthFailed => {
            NetServiceError::Auth("server rejected the credentials".to_owned())
        }
        SecureError::Io(inner) if is_timeout_io(&inner) => NetServiceError::Timeout,
        other => NetServiceError::Secure(other),
    }
}

/// Short name of a link message for protocol error strings.
pub(super) fn message_name(message: &Message) -> &'static str {
    match message {
        Message::Hello(_) => "hello",
        Message::Join(_) => "join",
        Message::Welcome(_) => "welcome",
        Message::Input(_) => "input",
        Message::Snapshot(_) => "snapshot",
        Message::Ack(_) => "ack",
        Message::CommandAck(_) => "command_ack",
        Message::Reject(_) => "reject",
        Message::Leave(_) => "leave",
    }
}
