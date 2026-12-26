//! `SceneClientService`: UDP suspend/resume and input submission.
//!
//! Split out of `scene_client.rs` in round 107; same code, own module.

use super::*;

impl SceneClientService {
    /// Explicitly suspends the UDP data plane: sends `UdpDisable` over TLS
    /// (when an offer was pending or UDP was active) and continues on TLS.
    /// No-op when UDP is not configured or already inactive.
    pub fn suspend_udp(&mut self) -> Result<(), SceneNetError> {
        match self.state {
            ClientState::Closed => return Err(SceneNetError::Closed),
            ClientState::Joined => {}
            ClientState::Connecting | ClientState::Disconnected => {
                return Err(SceneNetError::Protocol(
                    "client is not connected".to_owned(),
                ));
            }
        }
        let Some(udp) = self.udp.as_mut() else {
            return Ok(());
        };
        if !udp.suspend() {
            return Ok(());
        }
        let session = self
            .core
            .session()
            .ok_or_else(|| SceneNetError::Protocol("client has no bound session".to_owned()))?;
        let connection = self
            .connection
            .as_mut()
            .ok_or_else(|| SceneNetError::Protocol("connection missing".to_owned()))?;
        let frame = encode_client_message(&ClientMessage::UdpDisable, session)?;
        send_scene_bytes(connection, &frame)
    }

    /// Starts a fresh UDP offer on the existing (or newly bound) transport
    /// after a fallback or suspension and sends `UdpOffer` over TLS.
    pub fn resume_udp(&mut self) -> Result<(), SceneNetError> {
        match self.state {
            ClientState::Closed => return Err(SceneNetError::Closed),
            ClientState::Joined => {}
            ClientState::Connecting | ClientState::Disconnected => {
                return Err(SceneNetError::Protocol(
                    "client is not connected".to_owned(),
                ));
            }
        }
        let Some(udp) = self.udp.as_mut() else {
            return Ok(());
        };
        let Some(addr) = udp.resume()? else {
            return Ok(());
        };
        let session = self
            .core
            .session()
            .ok_or_else(|| SceneNetError::Protocol("client has no bound session".to_owned()))?;
        let connection = self
            .connection
            .as_mut()
            .ok_or_else(|| SceneNetError::Protocol("connection missing".to_owned()))?;
        let frame = encode_client_message(&ClientMessage::UdpOffer { addr }, session)?;
        send_scene_bytes(connection, &frame)
    }

    /// Number of successful reconnects (explicit or automatic).
    pub fn reconnect_count(&self) -> u64 {
        self.reconnect_count
    }

    /// Sends one generic input with a validated payload and returns its
    /// sequence number.
    ///
    /// Requires [`ClientState::Joined`] (`Closed` returns
    /// [`SceneNetError::Closed`]; `Disconnected`/`Connecting` return
    /// [`SceneNetError::Protocol`]). The payload is validated with
    /// [`ComponentValue::validate`] (invalid values fail with
    /// [`SceneNetError::Wire`]); the sequence starts at `1` and increases by
    /// one per successfully sent input. The server answers with a
    /// `CommandAck` processed by [`SceneClientService::poll`].
    ///
    /// When prediction is configured, prefer
    /// [`SceneClientService::predict_velocity`]; mixing the two advances the
    /// server sequence outside the predictor's timeline (the next
    /// reconciliation resets the predictor from the authoritative state).
    pub fn send_input(&mut self, payload: ComponentValue) -> Result<u64, SceneNetError> {
        match self.state {
            ClientState::Closed => return Err(SceneNetError::Closed),
            ClientState::Joined => {}
            ClientState::Connecting | ClientState::Disconnected => {
                return Err(SceneNetError::Protocol(
                    "client is not connected".to_owned(),
                ));
            }
        }
        let session = self
            .core
            .session()
            .ok_or_else(|| SceneNetError::Protocol("client has no bound session".to_owned()))?;
        let seq = self.core.next_input_seq;
        let following = seq
            .checked_add(1)
            .ok_or_else(|| SceneNetError::Protocol("input sequence exhausted".to_owned()))?;
        let message = ClientMessage::Input { seq, payload };
        encode_client_message(&message, session)?;
        match self.connection.as_mut() {
            Some(connection) => {
                match send_client_data(connection, &mut self.udp, session, &message) {
                    Ok(()) => {
                        self.core.next_input_seq = following;
                        Ok(seq)
                    }
                    Err(error) => {
                        self.lose_transport(format!("sending input failed: {error}"));
                        Err(error)
                    }
                }
            }
            None => {
                self.lose_transport("connection missing".to_owned());
                Err(SceneNetError::Protocol("connection missing".to_owned()))
            }
        }
    }
}
