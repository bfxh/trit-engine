//! Blocking TCP tests: real `TcpListener`/`TcpStream` on `127.0.0.1:0`, bounded
//! timeouts on every wait, and one joined server thread per test.
//!
//! The server loop below is deliberately a small single-threaded driver: it
//! shows how a caller owns the authority, feeds it frames read from a blocking
//! socket, ticks on accepted input, and sends `Welcome`/`Snapshot`/`CommandAck`/
//! `Reject` frames back. The crate itself ships no background thread.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use trit_kernel::ZoneId;
use trit_link::{
    connect_tcp, frame_tcp, snapshot_frame_len, Ack, Action, AuthoritativeServer, ClientId,
    FrameChannel, Hello, IdlePolicy, Input, Join, Leave, Message, Reject, RejectCode, Replica,
    ReplicaError, ServerConfig, ServerError, SessionToken, SubmitOutcome, Welcome, WireError,
    MAGIC, PROTOCOL_VERSION, TYPE_JOIN,
};

const IO_TIMEOUT: Duration = Duration::from_secs(2);
const ACCEPT_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

fn test_config() -> ServerConfig {
    ServerConfig {
        zone: ZoneId::new(3),
        spawn_center_mm: [0, 1_000, 0],
        spawn_spacing_mm: 2_000,
        player_half_mm: [200, 500, 200],
        player_mass: 70,
        dt_ns: 1_000_000_000 / 60,
        max_clients: 2,
        max_commands_per_tick: 4,
        max_pending_per_client: 4,
        max_speed_mm_s: 1_000,
        max_command_bytes: 512,
        max_snapshot_bytes: 4_096,
        seq_window: 8,
        idle_policy: IdlePolicy::Zero,
    }
}

fn input(welcome: &Welcome, seq: u64, velocity: [i64; 3]) -> Input {
    Input {
        client: welcome.client,
        session: welcome.session,
        seq,
        velocity_mm_s: velocity,
        action: Action::None,
    }
}

fn reject_message(error: &ServerError, client: ClientId, session: SessionToken) -> Message {
    let code = error.reject_code();
    Message::Reject(Reject {
        code,
        client,
        session,
        detail: code.message().to_owned(),
    })
}

fn send(channel: &mut FrameChannel<TcpStream>, message: &Message) -> Result<(), String> {
    channel
        .send(message)
        .map_err(|error| format!("send failed: {error}"))
}

/// Client-side bounded receive: every read has an OS timeout, so a missing
/// frame fails the test within the timeout instead of hanging.
fn recv_message(channel: &mut FrameChannel<TcpStream>) -> Message {
    match channel.recv() {
        Ok(Some(message)) => message,
        Ok(None) => panic!("unexpected EOF while waiting for a frame"),
        Err(error) => panic!("recv failed: {error}"),
    }
}

fn expect_welcome(channel: &mut FrameChannel<TcpStream>) -> Welcome {
    match recv_message(channel) {
        Message::Welcome(welcome) => welcome,
        other => panic!("expected Welcome, got {other:?}"),
    }
}

fn expect_snapshot(channel: &mut FrameChannel<TcpStream>) -> trit_link::Snapshot {
    match recv_message(channel) {
        Message::Snapshot(snapshot) => snapshot,
        other => panic!("expected Snapshot, got {other:?}"),
    }
}

fn expect_ack(channel: &mut FrameChannel<TcpStream>) -> trit_link::CommandAck {
    match recv_message(channel) {
        Message::CommandAck(ack) => ack,
        other => panic!("expected CommandAck, got {other:?}"),
    }
}

fn expect_reject(channel: &mut FrameChannel<TcpStream>) -> Reject {
    match recv_message(channel) {
        Message::Reject(reject) => reject,
        other => panic!("expected Reject, got {other:?}"),
    }
}

/// Accept one connection within `timeout` using a non-blocking poll loop, so a
/// missing client can never wedge the server thread in `accept`.
fn accept_with_timeout(listener: &TcpListener, timeout: Duration) -> io::Result<TcpStream> {
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + timeout;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false)?;
                return Ok(stream);
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(ErrorKind::TimedOut, "accept timed out"));
                }
                thread::sleep(Duration::from_millis(2));
            }
            Err(error) => return Err(error),
        }
    }
}

/// One blocking connection driver. The caller owns `server`; this loop decodes
/// client frames, applies them to the authority, ticks after every accepted
/// input, and writes replies back on the same connection.
fn serve_connection(
    server: &mut AuthoritativeServer,
    mut channel: FrameChannel<TcpStream>,
) -> Result<(), String> {
    let mut joined: Option<(ClientId, SessionToken)> = None;
    // Clean EOF or a transport timeout/error both end this connection.
    while let Ok(Some(message)) = channel.recv() {
        match message {
            Message::Hello(hello) => {
                for reply in server.handle_message(Message::Hello(hello)) {
                    send(&mut channel, &reply)?;
                }
            }
            Message::Join(join) => {
                let claimed = join.client;
                match server.join(join) {
                    Ok(welcome) => {
                        if joined.is_some() {
                            // This example server allows one session per TCP
                            // connection; roll the extra join back.
                            let _ = server.leave(welcome.client, welcome.session);
                            let reject = Reject {
                                code: RejectCode::UnexpectedMessage,
                                client: claimed,
                                session: SessionToken::NONE,
                                detail: RejectCode::UnexpectedMessage.message().to_owned(),
                            };
                            send(&mut channel, &Message::Reject(reject))?;
                            continue;
                        }
                        let snapshot = server
                            .snapshot_for(welcome.client)
                            .map_err(|error| format!("snapshot after join: {error}"))?;
                        joined = Some((welcome.client, welcome.session));
                        send(&mut channel, &Message::Welcome(welcome))?;
                        send(&mut channel, &Message::Snapshot(snapshot))?;
                    }
                    Err(error) => {
                        send(
                            &mut channel,
                            &reject_message(&error, claimed, SessionToken::NONE),
                        )?;
                    }
                }
            }
            Message::Input(input) => {
                let (client, session) = (input.client, input.session);
                match server.submit_command(input) {
                    Ok(SubmitOutcome::Queued { .. }) => {
                        let report = server.tick().map_err(|error| format!("tick: {error}"))?;
                        for ack in &report.acks {
                            send(&mut channel, &Message::CommandAck(ack.clone()))?;
                        }
                        if let Some((joined_client, _)) = joined {
                            let snapshot = server
                                .snapshot_for(joined_client)
                                .map_err(|error| format!("snapshot after tick: {error}"))?;
                            send(&mut channel, &Message::Snapshot(snapshot))?;
                        }
                    }
                    Ok(SubmitOutcome::Disconnected { .. }) => {
                        joined = None;
                    }
                    Err(error) => {
                        send(&mut channel, &reject_message(&error, client, session))?;
                    }
                }
            }
            Message::Ack(ack) => {
                let (client, session) = (ack.client, ack.session);
                if let Err(error) = server.ack_snapshot(ack) {
                    send(&mut channel, &reject_message(&error, client, session))?;
                }
            }
            Message::Leave(leave) => {
                let (client, session) = (leave.client, leave.session);
                match server.leave(client, session) {
                    Ok(_) => joined = None,
                    Err(error) => {
                        send(&mut channel, &reject_message(&error, client, session))?;
                    }
                }
            }
            other => {
                let (client, session) = match &other {
                    Message::Welcome(welcome) => (welcome.client, welcome.session),
                    Message::Snapshot(snapshot) => (snapshot.client, snapshot.session),
                    Message::CommandAck(ack) => (ack.client, ack.session),
                    Message::Reject(reject) => (reject.client, reject.session),
                    _ => (ClientId::NONE, SessionToken::NONE),
                };
                let reject = Reject {
                    code: RejectCode::UnexpectedMessage,
                    client,
                    session,
                    detail: RejectCode::UnexpectedMessage.message().to_owned(),
                };
                send(&mut channel, &Message::Reject(reject))?;
            }
        }
    }
    // Disconnect cleanup: drop the session and despawn its body.
    if let Some((client, session)) = joined.take() {
        let _ = server.leave(client, session);
    }
    Ok(())
}

/// Test A server: accept two connections sequentially (join/play/leave, then
/// reconnect) on one persistent authority.
fn reconnect_server_thread(
    listener: TcpListener,
    address_tx: mpsc::Sender<SocketAddr>,
    config: ServerConfig,
) -> Result<(), String> {
    let address = listener
        .local_addr()
        .map_err(|error| format!("local_addr: {error}"))?;
    address_tx
        .send(address)
        .map_err(|error| format!("send address: {error}"))?;

    let inbound = config.inbound_limits();
    let mut server =
        AuthoritativeServer::new(config).map_err(|error| format!("config: {error}"))?;

    for index in 1..=2 {
        let stream = accept_with_timeout(&listener, ACCEPT_TIMEOUT)
            .map_err(|error| format!("accept connection {index}: {error}"))?;
        let channel = frame_tcp(stream, Some(IO_TIMEOUT), Some(IO_TIMEOUT), inbound)
            .map_err(|error| format!("frame connection {index}: {error}"))?;
        serve_connection(&mut server, channel)?;
    }
    Ok(())
}

#[test]
fn tcp_join_input_snapshot_ack_and_reconnect() {
    let config = test_config();
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback listener");
    let (address_tx, address_rx) = mpsc::channel();
    let thread_config = config.clone();
    let handle =
        thread::spawn(move || reconnect_server_thread(listener, address_tx, thread_config));

    let address = address_rx
        .recv_timeout(IO_TIMEOUT)
        .expect("server thread publishes its address");
    let outbound = config.outbound_limits();
    let mut replica = Replica::new().with_limits(outbound);

    // ---- connection 1: Join, Input, Snapshot, Ack and protocol rejections ----
    {
        let mut client = connect_tcp(
            &address,
            CONNECT_TIMEOUT,
            Some(IO_TIMEOUT),
            Some(IO_TIMEOUT),
            outbound,
        )
        .expect("connect client 1");

        send(
            &mut client,
            &Message::Hello(Hello {
                name: "alice".to_owned(),
            }),
        )
        .expect("send hello");
        send(
            &mut client,
            &Message::Join(Join {
                client: ClientId::NONE,
                name: "alice".to_owned(),
            }),
        )
        .expect("send join");

        let welcome = expect_welcome(&mut client);
        let snapshot = expect_snapshot(&mut client);
        assert_eq!(welcome.client, ClientId::new(1));
        assert_eq!(welcome.session, SessionToken::new(1));
        assert_eq!(welcome.tick, 0);
        assert_eq!(snapshot.client, welcome.client);
        assert_eq!(snapshot.session, welcome.session);
        assert_eq!(snapshot.tick, 0);
        assert_eq!(snapshot.snapshot_seq, 1);
        assert_eq!(snapshot.players.len(), 1);
        assert_eq!(snapshot.players[0].client, welcome.client);
        assert_eq!(snapshot.players[0].body, welcome.body);
        assert_eq!(snapshot.players[0].center_mm, [0, 1_000, 0]);
        assert_eq!(snapshot.players[0].velocity_mm_s, [0, 0, 0]);
        assert!(snapshot.players[0].connected);

        replica.apply_welcome(&welcome).unwrap();
        replica.apply_snapshot(&snapshot).unwrap();
        assert_eq!(replica.tick(), Some(0));

        // Input seq 1: 600 mm/s on +X. The server applies it, ticks once, and
        // replies with CommandAck then a full snapshot.
        send(
            &mut client,
            &Message::Input(input(&welcome, 1, [600, 0, 0])),
        )
        .expect("send input 1");
        let ack = expect_ack(&mut client);
        assert_eq!(ack.client, welcome.client);
        assert_eq!(ack.session, welcome.session);
        assert_eq!(ack.tick, 1);
        assert_eq!(ack.processed_seq, 1);
        assert_eq!(ack.velocity_mm_s, [600, 0, 0]);
        assert!(!ack.clamped);
        let moved = expect_snapshot(&mut client);
        assert_eq!(moved.tick, 1);
        assert_eq!(moved.snapshot_seq, 2);
        assert_eq!(moved.players.len(), 1);
        assert_eq!(moved.players[0].last_seq, 1);
        assert_eq!(moved.players[0].velocity_mm_s, [600, 0, 0]);
        assert!(moved.players[0].center_mm[0] > 0);
        replica.apply_snapshot(&moved).unwrap();
        assert_eq!(replica.tick(), Some(1));

        // Acknowledge the applied snapshot tick; accepted silently.
        send(&mut client, &Message::Ack(replica.ack_latest().unwrap())).expect("send ack 1");

        // Input seq 2 with an absurd speed is clamped to the configured cap.
        send(
            &mut client,
            &Message::Input(input(&welcome, 2, [999_999, 0, 0])),
        )
        .expect("send input 2");
        let ack2 = expect_ack(&mut client);
        assert_eq!(ack2.tick, 2);
        assert_eq!(ack2.processed_seq, 2);
        assert!(ack2.clamped);
        assert_eq!(ack2.velocity_mm_s, [1_000, 0, 0]);
        let moved2 = expect_snapshot(&mut client);
        assert_eq!(moved2.tick, 2);
        assert_eq!(moved2.snapshot_seq, 3);
        assert_eq!(moved2.players[0].last_seq, 2);
        assert_eq!(moved2.players[0].velocity_mm_s, [1_000, 0, 0]);
        replica.apply_snapshot(&moved2).unwrap();
        assert_eq!(replica.tick(), Some(2));

        // Ack tick 2 is accepted; regressing and future acks are rejected.
        send(&mut client, &Message::Ack(replica.ack_latest().unwrap())).expect("send ack 2");
        send(
            &mut client,
            &Message::Ack(Ack {
                client: welcome.client,
                session: welcome.session,
                tick: 1,
            }),
        )
        .expect("send regressing ack");
        let reject = expect_reject(&mut client);
        assert_eq!(reject.code, RejectCode::AckRegressed);
        assert_eq!(reject.client, welcome.client);
        assert_eq!(reject.session, welcome.session);
        assert_eq!(reject.detail, RejectCode::AckRegressed.message());

        send(
            &mut client,
            &Message::Ack(Ack {
                client: welcome.client,
                session: welcome.session,
                tick: 99,
            }),
        )
        .expect("send future ack");
        assert_eq!(expect_reject(&mut client).code, RejectCode::AckFuture);

        // Bad session token, stale sequence, out-of-window sequence, unknown
        // client: all rejected over TCP without touching the session.
        send(
            &mut client,
            &Message::Input(Input {
                client: welcome.client,
                session: SessionToken::new(77),
                seq: 3,
                velocity_mm_s: [0, 0, 0],
                action: Action::None,
            }),
        )
        .expect("send bad-session input");
        let reject = expect_reject(&mut client);
        assert_eq!(reject.code, RejectCode::BadSession);
        assert_eq!(reject.session, SessionToken::new(77));

        send(&mut client, &Message::Input(input(&welcome, 2, [0, 0, 0])))
            .expect("send stale input");
        assert_eq!(expect_reject(&mut client).code, RejectCode::StaleSequence);

        send(&mut client, &Message::Input(input(&welcome, 50, [0, 0, 0])))
            .expect("send out-of-window input");
        assert_eq!(
            expect_reject(&mut client).code,
            RejectCode::SequenceTooFarAhead
        );

        send(
            &mut client,
            &Message::Input(Input {
                client: ClientId::new(9),
                session: welcome.session,
                seq: 1,
                velocity_mm_s: [500, 500, 500],
                action: Action::None,
            }),
        )
        .expect("send unknown-client input");
        let reject = expect_reject(&mut client);
        assert_eq!(reject.code, RejectCode::UnknownClient);
        assert_eq!(reject.client, ClientId::new(9));

        // The replica still holds only the accepted authoritative state.
        assert_eq!(replica.tick(), Some(2));
        assert_eq!(replica.players().len(), 1);
        assert_eq!(replica.player(welcome.client).unwrap().last_seq, 2);

        // Graceful leave; then dropping the socket signals EOF.
        send(
            &mut client,
            &Message::Leave(Leave {
                client: welcome.client,
                session: welcome.session,
            }),
        )
        .expect("send leave");
    }

    // ---- connection 2: reconnect gets fresh identity and a full snapshot ----
    {
        let mut client = connect_tcp(
            &address,
            CONNECT_TIMEOUT,
            Some(IO_TIMEOUT),
            Some(IO_TIMEOUT),
            outbound,
        )
        .expect("connect client 2 (reconnect)");
        send(
            &mut client,
            &Message::Join(Join {
                client: ClientId::NONE,
                name: "alice".to_owned(),
            }),
        )
        .expect("send rejoin");

        let welcome = expect_welcome(&mut client);
        let snapshot = expect_snapshot(&mut client);
        assert_eq!(welcome.client, ClientId::new(2));
        assert_eq!(welcome.session, SessionToken::new(2));
        assert_eq!(welcome.tick, 2);
        assert_eq!(snapshot.tick, 2);
        assert_eq!(snapshot.snapshot_seq, 4);
        assert_eq!(snapshot.client, welcome.client);
        assert_eq!(snapshot.session, welcome.session);
        assert_eq!(
            snapshot.players.len(),
            1,
            "full snapshot lists only connected players"
        );
        let me = &snapshot.players[0];
        assert_eq!(me.client, welcome.client);
        assert_ne!(me.client, ClientId::new(1));
        assert_eq!(me.body, welcome.body);
        // Server-chosen spawn for client 2: spawn_center + one 2 m slot on +X.
        assert_eq!(me.center_mm, [2_000, 1_000, 0]);
        assert_eq!(me.velocity_mm_s, [0, 0, 0]);
        assert_eq!(me.last_seq, 0);
        assert!(me.connected);

        // Rebinding the same replica drops its history; the full snapshot
        // restores state without any delta or prediction.
        let history_before = replica.history().len();
        assert!(history_before >= 1);
        replica.apply_welcome(&welcome).unwrap();
        assert!(replica.latest().is_none());
        assert!(replica.history().is_empty());
        replica.apply_snapshot(&snapshot).unwrap();
        assert_eq!(replica.tick(), Some(2));
        assert_eq!(replica.players().len(), 1);
        assert_eq!(
            replica.player(ClientId::new(1)).unwrap_err(),
            ReplicaError::UnknownPlayer(ClientId::new(1))
        );
        assert_eq!(replica.player(welcome.client).unwrap().body, welcome.body);

        // Duplicate Join ids are refused over TCP: the retired id 1 and the
        // currently active id 2.
        for claimed in [ClientId::new(1), welcome.client] {
            send(
                &mut client,
                &Message::Join(Join {
                    client: claimed,
                    name: "clone".to_owned(),
                }),
            )
            .expect("send duplicate-id join");
            let reject = expect_reject(&mut client);
            assert_eq!(reject.code, RejectCode::DuplicateClientId);
            assert_eq!(reject.client, claimed);
        }

        // The fresh session drives the fresh body.
        send(
            &mut client,
            &Message::Input(input(&welcome, 1, [300, 0, 0])),
        )
        .expect("send reconnect input");
        let ack = expect_ack(&mut client);
        assert_eq!(ack.tick, 3);
        assert_eq!(ack.processed_seq, 1);
        assert_eq!(ack.velocity_mm_s, [300, 0, 0]);
        let moved = expect_snapshot(&mut client);
        assert_eq!(moved.tick, 3);
        assert_eq!(moved.snapshot_seq, 5);
        assert_eq!(moved.players.len(), 1);
        assert_eq!(moved.players[0].client, welcome.client);
        assert_eq!(moved.players[0].last_seq, 1);
        assert!(moved.players[0].center_mm[0] > 0);
        replica.apply_snapshot(&moved).unwrap();
        assert_eq!(replica.tick(), Some(3));
        send(&mut client, &Message::Ack(replica.ack_latest().unwrap()))
            .expect("send reconnect ack");
    }

    let server_result = handle.join().expect("server thread must not panic");
    assert!(
        server_result.is_ok(),
        "server thread failed: {server_result:?}"
    );
}

/// Test B server: first connection stays joined while a second connection is
/// refused with `ServerFull`; after the first leaves, a third raw connection
/// sends an oversized declared length and is closed by the framing layer.
fn rejection_server_thread(
    listener: TcpListener,
    address_tx: mpsc::Sender<SocketAddr>,
    config: ServerConfig,
) -> Result<(), String> {
    let address = listener
        .local_addr()
        .map_err(|error| format!("local_addr: {error}"))?;
    address_tx
        .send(address)
        .map_err(|error| format!("send address: {error}"))?;

    let inbound = config.inbound_limits();
    let mut server =
        AuthoritativeServer::new(config).map_err(|error| format!("config: {error}"))?;

    // Connection 1 joins and stays connected.
    let stream1 = accept_with_timeout(&listener, ACCEPT_TIMEOUT)
        .map_err(|error| format!("accept 1: {error}"))?;
    let mut channel1 = frame_tcp(stream1, Some(IO_TIMEOUT), Some(IO_TIMEOUT), inbound)
        .map_err(|error| format!("frame 1: {error}"))?;
    let join1 = channel1
        .recv()
        .map_err(|error| format!("recv join 1: {error}"))?
        .ok_or_else(|| "eof before join 1".to_owned())?;
    for reply in server.handle_message(join1) {
        send(&mut channel1, &reply)?;
    }
    if server.client_count() != 1 {
        return Err(format!(
            "first join should connect one client, got {}",
            server.client_count()
        ));
    }

    // Connection 2 arrives while connection 1 is still joined → ServerFull.
    let stream2 = accept_with_timeout(&listener, ACCEPT_TIMEOUT)
        .map_err(|error| format!("accept 2: {error}"))?;
    let mut channel2 = frame_tcp(stream2, Some(IO_TIMEOUT), Some(IO_TIMEOUT), inbound)
        .map_err(|error| format!("frame 2: {error}"))?;
    let join2 = channel2
        .recv()
        .map_err(|error| format!("recv join 2: {error}"))?
        .ok_or_else(|| "eof before join 2".to_owned())?;
    let replies = server.handle_message(join2);
    if replies.len() != 1 || !matches!(replies[0], Message::Reject(_)) {
        return Err(format!(
            "expected one Reject for the full server, got {replies:?}"
        ));
    }
    for reply in &replies {
        send(&mut channel2, reply)?;
    }
    drop(channel2);
    if server.client_count() != 1 {
        return Err("the refused join must not change the session count".to_owned());
    }

    // Connection 1 leaves: session removed and body despawned.
    let leave = channel1
        .recv()
        .map_err(|error| format!("recv leave 1: {error}"))?
        .ok_or_else(|| "eof before leave".to_owned())?;
    let replies = server.handle_message(leave);
    if !replies.is_empty() {
        return Err(format!("unexpected reply to Leave: {replies:?}"));
    }
    if server.client_count() != 0 || server.world().body_count() != 0 {
        return Err("Leave must remove the session and despawn the body".to_owned());
    }
    drop(channel1);

    // Connection 3 sends a header with a declared length far above the inbound
    // limit; read_frame refuses it before allocating or reading a payload.
    let stream3 = accept_with_timeout(&listener, ACCEPT_TIMEOUT)
        .map_err(|error| format!("accept 3: {error}"))?;
    let mut channel3 = frame_tcp(stream3, Some(IO_TIMEOUT), Some(IO_TIMEOUT), inbound)
        .map_err(|error| format!("frame 3: {error}"))?;
    match channel3.recv() {
        Err(WireError::FrameTooLarge { .. }) => {}
        other => {
            return Err(format!(
                "expected FrameTooLarge on connection 3, got {other:?}"
            ))
        }
    }
    drop(channel3);
    Ok(())
}

#[test]
fn tcp_rejects_full_server_and_oversized_frames() {
    let mut config = test_config();
    config.max_clients = 1;
    assert!(snapshot_frame_len(config.max_clients) <= config.max_snapshot_bytes);
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback listener");
    let (address_tx, address_rx) = mpsc::channel();
    let thread_config = config.clone();
    let handle =
        thread::spawn(move || rejection_server_thread(listener, address_tx, thread_config));

    let address = address_rx
        .recv_timeout(IO_TIMEOUT)
        .expect("server thread publishes its address");
    let outbound = config.outbound_limits();

    // Connection 1 joins and remains open.
    let mut client1 = connect_tcp(
        &address,
        CONNECT_TIMEOUT,
        Some(IO_TIMEOUT),
        Some(IO_TIMEOUT),
        outbound,
    )
    .expect("connect client 1");
    send(
        &mut client1,
        &Message::Join(Join {
            client: ClientId::NONE,
            name: "first".to_owned(),
        }),
    )
    .expect("send join 1");
    let welcome = expect_welcome(&mut client1);
    let snapshot = expect_snapshot(&mut client1);
    assert_eq!(welcome.client, ClientId::new(1));
    assert_eq!(snapshot.players.len(), 1);

    // Connection 2: the server is full, so Join is refused over TCP.
    {
        let mut client2 = connect_tcp(
            &address,
            CONNECT_TIMEOUT,
            Some(IO_TIMEOUT),
            Some(IO_TIMEOUT),
            outbound,
        )
        .expect("connect client 2");
        send(
            &mut client2,
            &Message::Join(Join {
                client: ClientId::NONE,
                name: "second".to_owned(),
            }),
        )
        .expect("send join 2");
        let reject = expect_reject(&mut client2);
        assert_eq!(reject.code, RejectCode::ServerFull);
        assert_eq!(reject.client, ClientId::NONE);
        assert_eq!(reject.detail, RejectCode::ServerFull.message());
    }

    // Connection 1 leaves; the server removes its session and body.
    send(
        &mut client1,
        &Message::Leave(Leave {
            client: welcome.client,
            session: welcome.session,
        }),
    )
    .expect("send leave 1");
    drop(client1);

    // Connection 3: raw socket sends a header declaring u32::MAX payload bytes.
    // The server's read_frame refuses it with FrameTooLarge before allocating
    // and closes the connection without replying.
    {
        let mut raw = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT).expect("raw connect");
        raw.set_read_timeout(Some(IO_TIMEOUT))
            .expect("read timeout");
        raw.set_write_timeout(Some(IO_TIMEOUT))
            .expect("write timeout");
        let mut header = Vec::new();
        header.extend_from_slice(&MAGIC);
        header.push(PROTOCOL_VERSION);
        header.push(TYPE_JOIN);
        header.extend_from_slice(&u32::MAX.to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes());
        raw.write_all(&header).expect("write oversized header");
        raw.flush().expect("flush oversized header");
        let mut buffer = [0u8; 16];
        match raw.read(&mut buffer) {
            Ok(0) => {}
            Ok(read) => panic!("server must not answer a bad frame, got {read} bytes"),
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::ConnectionReset
                        | ErrorKind::ConnectionAborted
                        | ErrorKind::UnexpectedEof
                ) => {}
            Err(error) => panic!("unexpected raw read result: {error}"),
        }
    }

    let server_result = handle.join().expect("server thread must not panic");
    assert!(
        server_result.is_ok(),
        "server thread failed: {server_result:?}"
    );
}
