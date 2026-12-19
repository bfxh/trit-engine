//! Transport of scene protocol frames over an established
//! [`trit_secure::SecureConnection`].
//!
//! # Why a carrier envelope
//!
//! `trit-secure` exposes only [`SecureConnection::send_message`] /
//! [`SecureConnection::recv_message`], which carry `trit-link` messages over
//! the TLS stream, and the scene service must not modify `trit-secure` or
//! `trit-link`. Scene protocol frames are therefore carried as **opaque bytes
//! inside a neutral envelope**: a `trit-link` `Snapshot` message whose
//! `players` array is reused as a flat byte container (each player record
//! holds 72 unconstrained payload bytes: `client`, `body`, three `center_mm`
//! values, three `velocity_mm_s` values and `last_seq`; the `connected` flag
//! is always `false`). The envelope has no link semantics — the link fields
//! hold arbitrary bytes derived from the scene frame — and scene frames keep
//! their own independent `TRSC` wire format (see [`crate::scene_wire`]).
//! Authentication, confidentiality and integrity come from the TLS session
//! and the PSK/password/mTLS authentication performed before any envelope is
//! exchanged.
//!
//! # Envelope layout and fragmentation
//!
//! Every envelope carries [`SCENE_CARRIER_PLAYERS`] (24) player records at
//! most, i.e. 1728 raw bytes; the first 9 bytes of that area are an envelope
//! header and the rest is a chunk of one scene frame:
//!
//! | offset | size | field |
//! |--------|------|-------|
//! | 0 | 1 | envelope tag [`SCENE_CARRIER_TAG`] (`0x53`) |
//! | 1 | 4 | total scene frame length, little-endian `u32` |
//! | 5 | 4 | chunk offset inside the scene frame, little-endian `u32` |
//! | 9 | n | scene frame bytes (`n <= 1719` per envelope) |
//!
//! A scene frame larger than one envelope is split over consecutive
//! envelopes with strictly increasing offsets; because the TLS stream is
//! ordered and reliable, reassembly needs no sequence numbers beyond the
//! offset check. Total frame length is bounded by
//! [`crate::scene_wire::MAX_SCENE_FRAME_BYTES`] and the reassembly buffer
//! never grows above the declared total, so a malicious peer cannot cause an
//! unbounded allocation; any envelope violation is a protocol error that
//! closes only that connection.
//!
//! # Required secure limits
//!
//! One envelope message is `14 + 36 + 24 * 73 = 1802` bytes (`1802 =
//! SCENE_CARRIER_FRAME_BYTES`) and holds 24 player records. Both ends must
//! configure `trit_link::Limits` (through `trit_secure::SecureConfig::limits`)
//! with `max_players >= 24` and `max_frame_bytes >= 1802`; the defaults of
//! `trit_link` (`max_players` 64, `max_frame_bytes` 16 KiB) satisfy this, and
//! [`validate_scene_secure_limits`] is checked by
//! [`crate::SceneServerService::new`] and
//! [`crate::SceneClientService::connect`].
//!
//! # Blocking behavior
//!
//! [`SceneCarrierReader::recv_frame`] loops on blocking `recv_message` calls
//! until one complete scene frame is assembled, the peer closes cleanly
//! (`Ok(None)`) or a non-timeout error occurs. A socket read timeout
//! (`SecureConfig::io_timeout`) is reported as [`SceneNetError::Timeout`]
//! while **keeping** partially received envelope chunks, so a caller loop can
//! treat it as "no frame yet", check its own deadline and retry. Any other
//! error leaves the carrier state unusable; the caller closes the connection
//! and drops the reader.

use trit_link::{ClientId, Message, PlayerSnapshot, SessionToken, Snapshot};
use trit_secure::SecureConnection;

use crate::error::is_timeout_secure;
use crate::scene_error::SceneNetError;
use crate::scene_wire::{
    decode_client_message, decode_server_message, encode_client_message, encode_server_message,
    ClientMessage, SceneSessionToken, ServerMessage, MAX_SCENE_FRAME_BYTES,
};

/// Envelope tag byte stored in the first payload byte of every carrier
/// message.
pub const SCENE_CARRIER_TAG: u8 = 0x53;
/// Maximum number of `trit-link` player records used by one carrier envelope.
pub const SCENE_CARRIER_PLAYERS: usize = 24;
/// Envelope header size in bytes (tag plus total length and offset).
pub const SCENE_CARRIER_HEADER_BYTES: usize = 9;
/// Raw payload bytes one player record can carry (nine little-endian `u64`
/// fields; the `connected` flag is not used).
pub const SCENE_CARRIER_PLAYER_BYTES: usize = 72;
/// Scene frame bytes carried by one full envelope
/// (`24 * 72 - 9 = 1719`).
pub const SCENE_CARRIER_DATA_BYTES: usize =
    SCENE_CARRIER_PLAYERS * SCENE_CARRIER_PLAYER_BYTES - SCENE_CARRIER_HEADER_BYTES;
/// Encoded size of one full carrier envelope as a `trit-link` `Snapshot`
/// frame: 14 header + 36 snapshot header + `24 * 73` player bytes = 1802.
pub const SCENE_CARRIER_FRAME_BYTES: usize = 14 + 36 + SCENE_CARRIER_PLAYERS * 73;

/// Checks that `limits` can carry scene envelopes in both directions.
///
/// Requires `limits.max_players >= SCENE_CARRIER_PLAYERS` and
/// `limits.max_frame_bytes >= SCENE_CARRIER_FRAME_BYTES`; otherwise
/// [`SceneNetError::Config`] explains the missing bound. Both the
/// `SecureServer` and the `SecureConnector` limits must pass this check.
pub fn validate_scene_secure_limits(limits: &trit_link::Limits) -> Result<(), SceneNetError> {
    if limits.max_players < SCENE_CARRIER_PLAYERS {
        return Err(SceneNetError::Config(format!(
            "SecureConfig::limits.max_players is {}, the scene carrier needs at least {SCENE_CARRIER_PLAYERS}",
            limits.max_players
        )));
    }
    if limits.max_frame_bytes < SCENE_CARRIER_FRAME_BYTES {
        return Err(SceneNetError::Config(format!(
            "SecureConfig::limits.max_frame_bytes is {}, the scene carrier needs at least {SCENE_CARRIER_FRAME_BYTES}",
            limits.max_frame_bytes
        )));
    }
    Ok(())
}

fn bytes_to_players(data: &[u8]) -> Vec<PlayerSnapshot> {
    let (chunks, remainder) = data.as_chunks::<SCENE_CARRIER_PLAYER_BYTES>();
    debug_assert!(remainder.is_empty());
    chunks
        .iter()
        .map(|chunk| {
            let field = |index: usize| -> u64 {
                let start = index * 8;
                u64::from_le_bytes([
                    chunk[start],
                    chunk[start + 1],
                    chunk[start + 2],
                    chunk[start + 3],
                    chunk[start + 4],
                    chunk[start + 5],
                    chunk[start + 6],
                    chunk[start + 7],
                ])
            };
            PlayerSnapshot {
                client: ClientId::new(field(0)),
                body: field(1),
                center_mm: [field(2) as i64, field(3) as i64, field(4) as i64],
                velocity_mm_s: [field(5) as i64, field(6) as i64, field(7) as i64],
                last_seq: field(8),
                connected: false,
            }
        })
        .collect()
}

fn players_to_bytes(players: &[PlayerSnapshot]) -> Result<Vec<u8>, SceneNetError> {
    let mut data = Vec::with_capacity(players.len().saturating_mul(SCENE_CARRIER_PLAYER_BYTES));
    for player in players {
        if player.connected {
            return Err(SceneNetError::Protocol(
                "scene carrier envelope player flag must be false".to_owned(),
            ));
        }
        data.extend_from_slice(&player.client.get().to_le_bytes());
        data.extend_from_slice(&player.body.to_le_bytes());
        for axis in player.center_mm {
            data.extend_from_slice(&axis.to_le_bytes());
        }
        for axis in player.velocity_mm_s {
            data.extend_from_slice(&axis.to_le_bytes());
        }
        data.extend_from_slice(&player.last_seq.to_le_bytes());
    }
    Ok(data)
}

/// Splits one encoded scene frame into carrier envelope messages.
pub(crate) fn envelope_messages(frame: &[u8]) -> Result<Vec<Message>, SceneNetError> {
    if frame.is_empty() || frame.len() > MAX_SCENE_FRAME_BYTES {
        return Err(SceneNetError::Protocol(format!(
            "scene frame of {} bytes is outside 1..={MAX_SCENE_FRAME_BYTES}",
            frame.len()
        )));
    }
    let total = u32::try_from(frame.len()).map_err(|_| {
        SceneNetError::Protocol(format!(
            "scene frame of {} bytes cannot be carried",
            frame.len()
        ))
    })?;
    let mut messages = Vec::new();
    let mut offset = 0usize;
    while offset < frame.len() {
        let remaining = frame.len() - offset;
        let chunk_len = remaining.min(SCENE_CARRIER_DATA_BYTES);
        let needed = (SCENE_CARRIER_HEADER_BYTES + chunk_len).div_ceil(SCENE_CARRIER_PLAYER_BYTES);
        let packet_len = needed * SCENE_CARRIER_PLAYER_BYTES;
        let mut data = vec![0u8; packet_len];
        data[0] = SCENE_CARRIER_TAG;
        data[1..5].copy_from_slice(&total.to_le_bytes());
        let offset_u32 = u32::try_from(offset).map_err(|_| {
            SceneNetError::Protocol("scene frame offset cannot be carried".to_owned())
        })?;
        data[5..9].copy_from_slice(&offset_u32.to_le_bytes());
        data[SCENE_CARRIER_HEADER_BYTES..SCENE_CARRIER_HEADER_BYTES + chunk_len]
            .copy_from_slice(&frame[offset..offset + chunk_len]);
        let players = bytes_to_players(&data);
        messages.push(Message::Snapshot(Snapshot {
            client: ClientId::NONE,
            session: SessionToken::NONE,
            tick: 0,
            snapshot_seq: 0,
            players,
        }));
        offset += chunk_len;
    }
    Ok(messages)
}

/// Incremental reassembly of scene frames from carrier envelopes.
///
/// One reader belongs to one connection. Feed it to
/// [`read_client_message`] / [`read_server_message`] (or call
/// [`SceneCarrierReader::recv_frame`] directly for raw frame bytes). After a
/// transport or protocol error the connection must be closed and the reader
/// discarded; a timeout keeps partial state for the next call.
#[derive(Debug, Default)]
pub struct SceneCarrierReader {
    total_len: Option<usize>,
    buffered: Vec<u8>,
}

impl SceneCarrierReader {
    /// Creates an empty reader.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of scene frame bytes reassembled so far for the frame currently
    /// in progress.
    #[must_use]
    pub fn buffered_bytes(&self) -> usize {
        self.buffered.len()
    }

    /// Resets the reassembly buffer (for example when a fresh connection is
    /// installed).
    pub fn reset(&mut self) {
        self.total_len = None;
        self.buffered.clear();
    }

    /// Absorbs one carrier envelope; returns a complete scene frame when the
    /// envelope finishes it.
    pub(crate) fn absorb_link_message(
        &mut self,
        message: &Message,
    ) -> Result<Option<Vec<u8>>, SceneNetError> {
        let Message::Snapshot(snapshot) = message else {
            return Err(SceneNetError::Protocol(
                "unexpected trit-link message in the scene carrier envelope".to_owned(),
            ));
        };
        if snapshot.players.len() > SCENE_CARRIER_PLAYERS {
            return Err(SceneNetError::Protocol(format!(
                "scene carrier envelope holds {} players, limit is {SCENE_CARRIER_PLAYERS}",
                snapshot.players.len()
            )));
        }
        let data = players_to_bytes(&snapshot.players)?;
        if data.len() < SCENE_CARRIER_HEADER_BYTES {
            return Err(SceneNetError::Protocol(
                "scene carrier envelope is shorter than its header".to_owned(),
            ));
        }
        if data[0] != SCENE_CARRIER_TAG {
            return Err(SceneNetError::Protocol(
                "bad scene carrier envelope tag".to_owned(),
            ));
        }
        let total = u32::from_le_bytes([data[1], data[2], data[3], data[4]]) as usize;
        let offset = u32::from_le_bytes([data[5], data[6], data[7], data[8]]) as usize;
        if total == 0 || total > MAX_SCENE_FRAME_BYTES {
            return Err(SceneNetError::Protocol(format!(
                "scene carrier envelope declares invalid frame length {total}"
            )));
        }
        if offset != self.buffered.len() {
            return Err(SceneNetError::Protocol(format!(
                "scene carrier envelope offset {offset} does not match buffered length {}",
                self.buffered.len()
            )));
        }
        if let Some(existing) = self.total_len {
            if existing != total {
                return Err(SceneNetError::Protocol(
                    "scene carrier envelope changed the frame length mid-frame".to_owned(),
                ));
            }
        }
        let Some(remaining) = total.checked_sub(offset) else {
            return Err(SceneNetError::Protocol(
                "scene carrier envelope offset is past the frame length".to_owned(),
            ));
        };
        if remaining == 0 {
            return Err(SceneNetError::Protocol(
                "scene carrier envelope carries no new frame bytes".to_owned(),
            ));
        }
        let available = data.len() - SCENE_CARRIER_HEADER_BYTES;
        let chunk_len = available.min(remaining);
        if chunk_len == 0 {
            return Err(SceneNetError::Protocol(
                "scene carrier envelope has no payload space".to_owned(),
            ));
        }
        self.buffered.extend_from_slice(
            &data[SCENE_CARRIER_HEADER_BYTES..SCENE_CARRIER_HEADER_BYTES + chunk_len],
        );
        self.total_len = Some(total);
        if self.buffered.len() == total {
            let frame = std::mem::take(&mut self.buffered);
            self.total_len = None;
            return Ok(Some(frame));
        }
        Ok(None)
    }

    /// Reads carrier envelopes from `connection` until one complete scene
    /// frame is assembled.
    ///
    /// Returns `Ok(Some(frame))` for a complete frame, `Ok(None)` when the
    /// peer closed the TLS connection cleanly at an envelope boundary, and
    /// [`SceneNetError::Timeout`] when a socket read timed out before the
    /// frame completed (the partial frame is kept for the next call). Any
    /// other error is a transport or envelope protocol failure; the caller
    /// must close the connection.
    pub fn recv_frame(
        &mut self,
        connection: &mut SecureConnection,
    ) -> Result<Option<Vec<u8>>, SceneNetError> {
        loop {
            match connection.recv_message() {
                Ok(Some(message)) => {
                    if let Some(frame) = self.absorb_link_message(&message)? {
                        return Ok(Some(frame));
                    }
                }
                Ok(None) => return Ok(None),
                Err(error) if is_timeout_secure(&error) => return Err(SceneNetError::Timeout),
                Err(error) => return Err(SceneNetError::Secure(error)),
            }
        }
    }
}

/// Sends one already-encoded scene frame as one or more carrier envelopes.
///
/// The frame must be 1..=[`MAX_SCENE_FRAME_BYTES`] bytes; otherwise
/// [`SceneNetError::Protocol`] is returned without writing anything. If a
/// `send_message` call fails part-way, the TLS stream is left mid-frame and
/// the connection must be closed by the caller.
pub fn send_scene_bytes(
    connection: &mut SecureConnection,
    frame: &[u8],
) -> Result<(), SceneNetError> {
    let messages = envelope_messages(frame)?;
    for message in messages {
        connection.send_message(&message)?;
    }
    Ok(())
}

/// Encodes and sends one client-to-server scene message over `connection`.
///
/// See [`encode_client_message`] for how `session` is used; `Join` ignores it.
pub fn send_client_message(
    connection: &mut SecureConnection,
    message: &ClientMessage,
    session: SceneSessionToken,
) -> Result<(), SceneNetError> {
    let frame = encode_client_message(message, session)?;
    send_scene_bytes(connection, &frame)
}

/// Encodes and sends one server-to-client scene message over `connection`.
pub fn send_server_message(
    connection: &mut SecureConnection,
    message: &ServerMessage,
) -> Result<(), SceneNetError> {
    let frame = encode_server_message(message)?;
    send_scene_bytes(connection, &frame)
}

/// Reads and decodes one client-to-server message (used by raw test peers and
/// tools; the server worker reads frames through [`SceneCarrierReader`]).
///
/// Returns `Ok(None)` on a clean EOF and [`SceneNetError::Timeout`] on a
/// socket read timeout with partial carrier state kept in `reader`.
pub fn read_client_message(
    reader: &mut SceneCarrierReader,
    connection: &mut SecureConnection,
) -> Result<Option<(SceneSessionToken, ClientMessage)>, SceneNetError> {
    match reader.recv_frame(connection)? {
        None => Ok(None),
        Some(frame) => Ok(Some(decode_client_message(&frame)?)),
    }
}

/// Reads and decodes one server-to-client message.
///
/// Returns `Ok(None)` on a clean EOF and [`SceneNetError::Timeout`] on a
/// socket read timeout with partial carrier state kept in `reader`.
pub fn read_server_message(
    reader: &mut SceneCarrierReader,
    connection: &mut SecureConnection,
) -> Result<Option<ServerMessage>, SceneNetError> {
    match reader.recv_frame(connection)? {
        None => Ok(None),
        Some(frame) => Ok(Some(decode_server_message(&frame)?)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use trit_link::Limits;

    #[test]
    fn limits_validation_reports_missing_bounds() {
        let ok = Limits {
            max_frame_bytes: SCENE_CARRIER_FRAME_BYTES,
            max_players: SCENE_CARRIER_PLAYERS,
            ..Limits::default()
        };
        assert!(validate_scene_secure_limits(&ok).is_ok());
        assert!(validate_scene_secure_limits(&Limits::default()).is_ok());

        let small_frame = Limits {
            max_frame_bytes: SCENE_CARRIER_FRAME_BYTES - 1,
            ..ok
        };
        assert!(matches!(
            validate_scene_secure_limits(&small_frame),
            Err(SceneNetError::Config(_))
        ));
        let few_players = Limits {
            max_players: SCENE_CARRIER_PLAYERS - 1,
            ..ok
        };
        assert!(matches!(
            validate_scene_secure_limits(&few_players),
            Err(SceneNetError::Config(_))
        ));
    }

    #[test]
    fn envelope_round_trips_frames_of_every_size_boundary() {
        for size in [
            1usize,
            9,
            71,
            72,
            100,
            SCENE_CARRIER_DATA_BYTES - 1,
            SCENE_CARRIER_DATA_BYTES,
            SCENE_CARRIER_DATA_BYTES + 1,
            SCENE_CARRIER_DATA_BYTES * 3 + 17,
        ] {
            let frame: Vec<u8> = (0..size).map(|index| (index % 251) as u8).collect();
            let messages = envelope_messages(&frame).expect("envelopes");
            assert!(!messages.is_empty());
            let mut reader = SceneCarrierReader::new();
            let mut collected = None;
            for (index, message) in messages.iter().enumerate() {
                match &message {
                    Message::Snapshot(snapshot) => {
                        assert!(snapshot.players.len() <= SCENE_CARRIER_PLAYERS);
                        assert!(trit_link::encode(message).len() <= SCENE_CARRIER_FRAME_BYTES);
                    }
                    other => panic!("unexpected envelope message {other:?}"),
                }
                let outcome = reader.absorb_link_message(message).expect("absorb");
                if index + 1 == messages.len() {
                    let complete = outcome.expect("last envelope completes the frame");
                    assert!(collected.is_none());
                    collected = Some(complete);
                } else {
                    assert!(outcome.is_none());
                }
            }
            assert_eq!(collected.expect("frame"), frame);
            assert_eq!(reader.buffered_bytes(), 0);
        }
    }

    #[test]
    fn envelope_violations_are_protocol_errors() {
        let frame = vec![7u8; SCENE_CARRIER_DATA_BYTES + 100];
        let messages = envelope_messages(&frame).unwrap();
        assert!(messages.len() >= 2);
        let envelope = messages[0].clone();

        // Wrong link message kind.
        let mut reader = SceneCarrierReader::new();
        assert!(matches!(
            reader.absorb_link_message(&Message::Hello(trit_link::Hello {
                name: "x".to_owned()
            })),
            Err(SceneNetError::Protocol(_))
        ));

        // Connected flag set in a player record.
        let Message::Snapshot(mut snapshot) = envelope.clone() else {
            unreachable!()
        };
        snapshot.players[0].connected = true;
        let mut reader = SceneCarrierReader::new();
        assert!(matches!(
            reader.absorb_link_message(&Message::Snapshot(snapshot)),
            Err(SceneNetError::Protocol(_))
        ));

        // Bad tag.
        let Message::Snapshot(mut snapshot) = envelope.clone() else {
            unreachable!()
        };
        snapshot.players[0].client = ClientId::new(snapshot.players[0].client.get() & !0xff);
        let mut reader = SceneCarrierReader::new();
        assert!(matches!(
            reader.absorb_link_message(&Message::Snapshot(snapshot)),
            Err(SceneNetError::Protocol(_))
        ));

        // Offset mismatch (second envelope with wrong offset).
        let mut reader = SceneCarrierReader::new();
        assert!(reader.absorb_link_message(&envelope).unwrap().is_none());
        let Message::Snapshot(mut snapshot) = envelope.clone() else {
            unreachable!()
        };
        // Corrupt offset field (bytes 5..9 of the payload area live in the
        // first player record).
        let client = snapshot.players[0].client.get().to_le_bytes();
        let mut client_bytes = client;
        client_bytes[5] = client_bytes[5].wrapping_add(1);
        snapshot.players[0].client = ClientId::new(u64::from_le_bytes(client_bytes));
        assert!(matches!(
            reader.absorb_link_message(&Message::Snapshot(snapshot)),
            Err(SceneNetError::Protocol(_))
        ));

        // Declared total length above the scene frame limit.
        let mut reader = SceneCarrierReader::new();
        let mut data = vec![0u8; SCENE_CARRIER_PLAYERS * SCENE_CARRIER_PLAYER_BYTES];
        data[0] = SCENE_CARRIER_TAG;
        let too_large = (MAX_SCENE_FRAME_BYTES as u32) + 1;
        data[1..5].copy_from_slice(&too_large.to_le_bytes());
        let players = bytes_to_players(&data);
        let message = Message::Snapshot(Snapshot {
            client: ClientId::NONE,
            session: SessionToken::NONE,
            tick: 0,
            snapshot_seq: 0,
            players,
        });
        assert!(matches!(
            reader.absorb_link_message(&message),
            Err(SceneNetError::Protocol(_))
        ));
    }

    #[test]
    fn oversized_frames_are_rejected_before_writing() {
        assert!(matches!(
            envelope_messages(&[]),
            Err(SceneNetError::Protocol(_))
        ));
        assert!(matches!(
            envelope_messages(&vec![0u8; MAX_SCENE_FRAME_BYTES + 1]),
            Err(SceneNetError::Protocol(_))
        ));
    }
}
