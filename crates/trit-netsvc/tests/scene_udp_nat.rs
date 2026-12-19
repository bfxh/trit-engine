//! Reliable UDP data plane in NAT relay mode: both the scene server and the
//! client establish their channel through `establish_udp_channel`, a real
//! `RelayServer` forwards the reliable handshake, inputs, command acks and
//! snapshots.

mod common;
mod scene_common;

use std::net::{SocketAddr, UdpSocket};
use std::time::Duration;

use common::*;
use scene_common::*;
use trit_nat::{RelayConfig, RelayServer};
use trit_netcode::ReliableConfig;
use trit_netsvc::{
    NatUdpConfig, ResourceInputHandler, SceneClientConfig, SceneServerConfig, SceneUdpClientConfig,
    SceneUdpServerConfig, SceneUdpServerNatConfig,
};
use trit_scene::ComponentValue;

fn loopback(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}

/// A loopback UDP address with nothing bound to it, forcing relay fallback.
fn dead_addr() -> SocketAddr {
    let socket = UdpSocket::bind("127.0.0.1:0").expect("bind probe socket");
    let addr = socket.local_addr().expect("probe addr");
    drop(socket);
    addr
}

fn relay_nat(relay: SocketAddr, dead: SocketAddr, token: [u8; 16]) -> NatUdpConfig {
    NatUdpConfig::new(loopback(0), relay, dead, token, 1)
        .with_attempt_timeout(Duration::from_millis(15))
}

#[test]
fn nat_relay_mode_carries_handshake_inputs_acks_and_snapshots() {
    let id = test_identity();
    let mut runtime = new_scene_runtime(SCENE_DT_NS);
    spawn_entity(&mut runtime, [0, 0, 0]);
    let mut relay = RelayServer::bind("127.0.0.1:0", RelayConfig::default()).expect("relay");
    let relay_addr = relay.local_addr().expect("relay addr");
    let token = [0x5au8; 16];
    let reliable = ReliableConfig {
        max_datagram_bytes: 1024,
        ..ReliableConfig::default()
    };
    let server_udp = SceneUdpServerConfig {
        bind_addr: loopback(0),
        reliable,
        nat: Some(SceneUdpServerNatConfig {
            bind_addr: loopback(0),
            relay_server: relay_addr,
            peer_addr: dead_addr(),
            token,
            max_direct_attempts: 1,
            attempt_timeout: Duration::from_millis(15),
        }),
    };
    let config = SceneServerConfig {
        udp: Some(server_udp),
        ..scene_manual_config(50)
    };
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A)],
        runtime,
        config,
        Box::new(ResourceInputHandler::new()),
    );
    let client_udp = SceneUdpClientConfig {
        reliable,
        ..SceneUdpClientConfig::direct(loopback(0)).with_nat(relay_nat(
            relay_addr,
            dead_addr(),
            token,
        ))
    };
    let client_config = SceneClientConfig {
        udp: Some(client_udp),
        ..scene_client_config(None)
    };
    let mut client = run_while_driving_scene_server(&mut server, || {
        connect_scene_client(
            &id,
            addr,
            "alice",
            psk_auth("alice", SECRET_A),
            client_config,
        )
    })
    .expect("alice joins with NAT UDP configured");
    let client_id = client.client_id().unwrap();
    assert!(client.udp_offered() || client.udp_active());
    assert!(server.udp_local_addr().is_some());

    // Drive the relay plus both endpoints until the NAT data plane handshake
    // completes.
    assert!(
        drive_until(|| {
            let _ = server.poll(Duration::from_millis(2));
            let _ = client.poll(Duration::from_millis(4));
            for _ in 0..8 {
                let _ = relay.poll_once(Duration::from_millis(1));
            }
            client.udp_active() && server.udp_ready_clients().contains(&client_id)
        }),
        "NAT UDP handshake did not complete: client={:?} server={:?}",
        client.udp_stats(),
        server.udp_stats()
    );
    assert_eq!(client.udp_stats().handshakes, 1);
    assert_eq!(server.udp_stats().handshakes, 1);
    assert!(
        relay.session_count() >= 1,
        "both endpoints share the relay session"
    );

    // Input + command ack travel through the relay data plane.
    assert_eq!(client.send_input(ComponentValue::Int(11)).unwrap(), 1);
    assert!(drive_until(|| {
        let _ = server.poll(Duration::from_millis(2));
        let _ = client.poll(Duration::from_millis(4));
        for _ in 0..8 {
            let _ = relay.poll_once(Duration::from_millis(1));
        }
        server.stats().inputs == 1
            && server.stats().command_acks == 1
            && client
                .last_command_ack()
                .is_some_and(|ack| ack.seq == 1 && ack.accepted)
    }));
    assert_eq!(
        server.runtime().resources().get("net.input.1"),
        Some(&ComponentValue::Int(11))
    );

    // The tick snapshot is delivered through the relay.
    let sent_before = server.udp_stats().messages_sent;
    let report = server.step_once().unwrap();
    assert_eq!(report.ticks, 1);
    assert!(server.udp_stats().messages_sent > sent_before);
    assert!(drive_until(|| {
        let _ = server.poll(Duration::from_millis(2));
        let _ = client.poll(Duration::from_millis(4));
        for _ in 0..8 {
            let _ = relay.poll_once(Duration::from_millis(1));
        }
        client.tick() == 1
    }));
    assert_eq!(client.replicated().tick, 1);
    assert!(client.udp_stats().packets_sent > 0 && client.udp_stats().packets_received > 0);
    assert!(server.udp_stats().packets_sent > 0 && server.udp_stats().packets_received > 0);
    assert!(client.udp_active());

    drop(client);
    let _ = server.shutdown();
}
