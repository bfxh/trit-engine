//! Per-connection pipeline: connection ids, commands, events, worker and accept loops.
//!
//! Split out of `scene_server.rs` in round 107; same code, own module.

use super::*;

/// Identifier of one accepted connection inside the service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct SceneConnId(u64);

/// Commands sent from the service to a connection worker.
#[derive(Debug)]
pub(super) enum SceneConnCommand {
    /// Wrap and send one already-encoded scene frame.
    Send(Vec<u8>),
    /// Close the connection and stop the worker.
    Close,
}

/// Events sent from the accept thread and connection workers to the service.
#[derive(Debug)]
pub(super) enum SceneEvent {
    Connected {
        conn_id: SceneConnId,
        identity: String,
        commands: SyncSender<SceneConnCommand>,
        close: Arc<AtomicBool>,
    },
    AcceptFailed,
    Inbound {
        conn_id: SceneConnId,
        session: SceneSessionToken,
        message: ClientMessage,
    },
    Closed {
        conn_id: SceneConnId,
    },
    Failed {
        conn_id: SceneConnId,
    },
    BadFrame {
        conn_id: SceneConnId,
    },
}

/// Outcome of trying to queue one outbound frame to a connection worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Delivery {
    Sent,
    Full,
    Gone,
}

/// One tracked authenticated connection.
#[derive(Debug)]
pub(super) struct SceneConnection {
    pub(super) identity: String,
    pub(super) commands: SyncSender<SceneConnCommand>,
    pub(super) close: Arc<AtomicBool>,
    pub(super) joined: Option<(SceneClientId, SceneSessionToken)>,
}

/// One scene session tracked by the service.
#[derive(Debug)]
pub(super) struct SceneSessionEntry {
    pub(super) identity: String,
    pub(super) name: String,
    pub(super) session: SceneSessionToken,
    pub(super) online: Option<SceneConnId>,
    pub(super) last_input_seq: u64,
    pub(super) queued_max_seq: u64,
    pub(super) acked_tick: Option<u64>,
    pub(super) last_sent_tick: u64,
    pub(super) force_full: bool,
    /// Minimum ack tick that may clear `force_full`; `None` allows any ack.
    pub(super) force_full_after: Option<u64>,
}

/// One accepted input waiting for the next recorded tick batch.
#[derive(Debug)]
pub(super) struct PendingInput {
    pub(super) client: SceneClientId,
    pub(super) seq: u64,
    pub(super) payload: ComponentValue,
}

/// Truncates handler-provided text to the scene wire text bound on a UTF-8
/// character boundary.
pub(super) fn truncate_scene_text(text: &str) -> String {
    if text.len() <= MAX_SCENE_TEXT_BYTES {
        return text.to_owned();
    }
    let mut end = MAX_SCENE_TEXT_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// Worker loop for one accepted [`SecureConnection`].
///
/// Alternates between draining outbound commands and blocking on carrier
/// envelope reads. The `close` flag is set by the service whenever it stops
/// tracking the connection, so a worker exits on its own even if its command
/// queue is full.
pub(super) fn scene_connection_worker(
    conn_id: SceneConnId,
    mut connection: SecureConnection,
    commands: Receiver<SceneConnCommand>,
    events: SyncSender<SceneEvent>,
    close: Arc<AtomicBool>,
) {
    let mut reader = SceneCarrierReader::new();
    loop {
        if close.load(Ordering::SeqCst) {
            return;
        }
        loop {
            match commands.try_recv() {
                Ok(SceneConnCommand::Send(frame)) => {
                    if send_scene_bytes(&mut connection, &frame).is_err() {
                        if !close.load(Ordering::SeqCst) {
                            let _ = events.send(SceneEvent::Failed { conn_id });
                        }
                        return;
                    }
                }
                Ok(SceneConnCommand::Close) => return,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        match reader.recv_frame(&mut connection) {
            Ok(Some(raw)) => match decode_client_message(&raw) {
                Ok((session, message)) => {
                    if events
                        .send(SceneEvent::Inbound {
                            conn_id,
                            session,
                            message,
                        })
                        .is_err()
                    {
                        return;
                    }
                }
                Err(_) => {
                    if !close.load(Ordering::SeqCst) {
                        let _ = events.send(SceneEvent::BadFrame { conn_id });
                    }
                    return;
                }
            },
            Ok(None) => {
                if !close.load(Ordering::SeqCst) {
                    let _ = events.send(SceneEvent::Closed { conn_id });
                }
                return;
            }
            Err(SceneNetError::Timeout) => {}
            Err(SceneNetError::Protocol(_)) => {
                if !close.load(Ordering::SeqCst) {
                    let _ = events.send(SceneEvent::BadFrame { conn_id });
                }
                return;
            }
            Err(_) => {
                if !close.load(Ordering::SeqCst) {
                    let _ = events.send(SceneEvent::Failed { conn_id });
                }
                return;
            }
        }
    }
}

/// Accept thread: performs blocking `trit-secure` accepts (TLS, optional mTLS
/// and PSK/password authentication) and spawns one worker per connection.
pub(super) fn scene_accept_loop(
    secure: Arc<SecureServer>,
    events: SyncSender<SceneEvent>,
    handles: mpsc::Sender<(SceneConnId, JoinHandle<()>)>,
    stop: Arc<AtomicBool>,
    outbox_capacity: usize,
) {
    let mut next_id: u64 = 1;
    while !stop.load(Ordering::SeqCst) {
        match secure.accept() {
            Ok(connection) => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let conn_id = SceneConnId(next_id);
                next_id = next_id.wrapping_add(1);
                let identity = connection.peer_identity().to_owned();
                let (commands_tx, commands_rx) =
                    mpsc::sync_channel::<SceneConnCommand>(outbox_capacity);
                let close = Arc::new(AtomicBool::new(false));
                let connected = SceneEvent::Connected {
                    conn_id,
                    identity,
                    commands: commands_tx,
                    close: Arc::clone(&close),
                };
                // Announce the connection before its worker can emit events so
                // the service always sees `Connected` first.
                if events.send(connected).is_err() {
                    break;
                }
                let worker_events = events.clone();
                let spawned = thread::Builder::new()
                    .name(format!("trit-netsvc-scene-conn-{}", conn_id.0))
                    .spawn(move || {
                        scene_connection_worker(
                            conn_id,
                            connection,
                            commands_rx,
                            worker_events,
                            close,
                        )
                    });
                match spawned {
                    Ok(handle) => {
                        if handles.send((conn_id, handle)).is_err() {
                            break;
                        }
                    }
                    Err(_) => {
                        if events.send(SceneEvent::Failed { conn_id }).is_err() {
                            break;
                        }
                    }
                }
            }
            Err(_) => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if events.send(SceneEvent::AcceptFailed).is_err() {
                    break;
                }
                // Never spin hot if the listener itself keeps failing.
                thread::sleep(Duration::from_millis(1));
            }
        }
    }
}
