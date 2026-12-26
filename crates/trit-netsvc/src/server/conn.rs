//! Per-connection pipeline: connection ids, commands, events, worker and accept loops.
//!
//! Split out of `server.rs` in round 107; same code, own module.

use super::*;

/// Identifier of one accepted connection inside the service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct ConnId(u64);

/// Commands sent from the service to a connection worker.
#[derive(Debug)]
pub(super) enum ConnCommand {
    /// Encode and send one link message over the connection.
    Send(Message),
    /// Close the connection and stop the worker.
    Close,
}

/// Events sent from the accept thread and connection workers to the service.
#[derive(Debug)]
pub(super) enum Event {
    Connected {
        conn_id: ConnId,
        identity: String,
        commands: SyncSender<ConnCommand>,
        close: Arc<AtomicBool>,
    },
    AcceptFailed,
    Inbound {
        conn_id: ConnId,
        message: Message,
    },
    Closed {
        conn_id: ConnId,
    },
    Failed {
        conn_id: ConnId,
    },
}

/// Outcome of trying to queue one outbound message to a connection worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Delivery {
    Sent,
    Full,
    Gone,
}

/// One tracked authenticated connection.
#[derive(Debug)]
pub(super) struct Connection {
    pub(super) identity: String,
    pub(super) commands: SyncSender<ConnCommand>,
    pub(super) close: Arc<AtomicBool>,
    pub(super) joined: Option<ClientId>,
}

/// One authority session tracked by the service.
#[derive(Debug)]
pub(super) struct SessionEntry {
    pub(super) identity: String,
    pub(super) name: String,
    pub(super) welcome: Welcome,
    pub(super) online: Option<ConnId>,
}

/// Worker loop for one accepted [`SecureConnection`].
///
/// Alternates between draining outbound commands and blocking on
/// `recv_message` (bounded by the connection's `io_timeout`). The `close`
/// flag is set by the service whenever it stops tracking the connection, so a
/// worker exits on its own even if its command queue is full.
pub(super) fn connection_worker(
    conn_id: ConnId,
    mut connection: SecureConnection,
    commands: Receiver<ConnCommand>,
    events: SyncSender<Event>,
    close: Arc<AtomicBool>,
) {
    loop {
        if close.load(Ordering::SeqCst) {
            return;
        }
        loop {
            match commands.try_recv() {
                Ok(ConnCommand::Send(message)) => {
                    if connection.send_message(&message).is_err() {
                        if !close.load(Ordering::SeqCst) {
                            let _ = events.send(Event::Failed { conn_id });
                        }
                        return;
                    }
                }
                Ok(ConnCommand::Close) => return,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        match connection.recv_message() {
            Ok(Some(message)) => {
                if events.send(Event::Inbound { conn_id, message }).is_err() {
                    return;
                }
            }
            Ok(None) => {
                if !close.load(Ordering::SeqCst) {
                    let _ = events.send(Event::Closed { conn_id });
                }
                return;
            }
            Err(error) if is_timeout_secure(&error) => {}
            Err(_) => {
                if !close.load(Ordering::SeqCst) {
                    let _ = events.send(Event::Failed { conn_id });
                }
                return;
            }
        }
    }
}

/// Accept thread: performs blocking `trit-secure` accepts (TLS, optional mTLS
/// and authentication) and spawns one worker per accepted connection.
pub(super) fn accept_loop(
    secure: Arc<SecureServer>,
    events: SyncSender<Event>,
    handles: mpsc::Sender<(ConnId, JoinHandle<()>)>,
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
                let conn_id = ConnId(next_id);
                next_id = next_id.wrapping_add(1);
                let identity = connection.peer_identity().to_owned();
                let (commands_tx, commands_rx) = mpsc::sync_channel::<ConnCommand>(outbox_capacity);
                let close = Arc::new(AtomicBool::new(false));
                let connected = Event::Connected {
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
                    .name(format!("trit-netsvc-conn-{}", conn_id.0))
                    .spawn(move || {
                        connection_worker(conn_id, connection, commands_rx, worker_events, close)
                    });
                match spawned {
                    Ok(handle) => {
                        if handles.send((conn_id, handle)).is_err() {
                            break;
                        }
                    }
                    Err(_) => {
                        if events.send(Event::Failed { conn_id }).is_err() {
                            break;
                        }
                    }
                }
            }
            Err(_) => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if events.send(Event::AcceptFailed).is_err() {
                    break;
                }
                // Never spin hot if the listener itself keeps failing.
                thread::sleep(Duration::from_millis(1));
            }
        }
    }
}
