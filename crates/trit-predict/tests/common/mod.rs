//! Helpers shared by the integration tests: a real trit-link authority, a
//! joined client, and pure integer reference arithmetic for hand checks.
#![allow(dead_code)]

use trit_link::{
    AuthoritativeServer, ClientId, Join, PlayerSnapshot, ServerConfig, Snapshot, Welcome,
};
use trit_predict::{PredictionConfig, Predictor};

/// Join one client on `server` and return its real welcome.
pub fn join(server: &mut AuthoritativeServer, name: &str) -> Welcome {
    server
        .join(Join {
            client: ClientId::NONE,
            name: name.to_owned(),
        })
        .expect("join should succeed")
}

/// Build a real snapshot for `client`.
pub fn snapshot_for(server: &mut AuthoritativeServer, client: ClientId) -> Snapshot {
    server
        .snapshot_for(client)
        .expect("snapshot should be built")
}

/// The local player's entry in a snapshot.
pub fn own(snapshot: &Snapshot, client: ClientId) -> &PlayerSnapshot {
    snapshot
        .players
        .iter()
        .find(|player| player.client == client)
        .expect("snapshot should list the client")
}

/// Mutable access to the local player's entry in a snapshot.
pub fn own_mut(snapshot: &mut Snapshot, client: ClientId) -> &mut PlayerSnapshot {
    snapshot
        .players
        .iter_mut()
        .find(|player| player.client == client)
        .expect("snapshot should list the client")
}

/// Reference free-body step for one axis, written out independently of the
/// crate: nearest millimetre, halves away from zero, `i128` intermediates.
pub fn step_mm(velocity_mm_s: i64, dt_ns: u64) -> i64 {
    let n = i128::from(velocity_mm_s) * i128::from(dt_ns);
    let half = 500_000_000i128;
    let step = if n >= 0 {
        (n + half) / 1_000_000_000
    } else {
        (n - half) / 1_000_000_000
    };
    i64::try_from(step).expect("test step fits i64")
}

/// Reference free-body step for all three axes.
pub fn step3(velocity_mm_s: [i64; 3], dt_ns: u64) -> [i64; 3] {
    [
        step_mm(velocity_mm_s[0], dt_ns),
        step_mm(velocity_mm_s[1], dt_ns),
        step_mm(velocity_mm_s[2], dt_ns),
    ]
}

/// Componentwise sum for small test coordinates.
pub fn add3(a: [i64; 3], b: [i64; 3]) -> [i64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

/// Componentwise difference for small test coordinates.
pub fn sub3(a: [i64; 3], b: [i64; 3]) -> [i64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// Clamp a velocity like the authority's command clamp.
pub fn clamp3(velocity_mm_s: [i64; 3], max_speed_mm_s: i64) -> [i64; 3] {
    [
        velocity_mm_s[0].clamp(-max_speed_mm_s, max_speed_mm_s),
        velocity_mm_s[1].clamp(-max_speed_mm_s, max_speed_mm_s),
        velocity_mm_s[2].clamp(-max_speed_mm_s, max_speed_mm_s),
    ]
}

/// A predictor bound to `welcome` with a config copied from `server`.
pub fn predictor_for(welcome: &Welcome, server: &AuthoritativeServer) -> Predictor {
    let config = PredictionConfig::from_server_config(server.config())
        .expect("server config should fit predictor bounds");
    Predictor::new(welcome, config).expect("welcome should be valid")
}

/// A default server with one joined client whose first snapshot has been
/// reconciled: tick 0, centre `[0, 0, 0]`, no pending inputs, `next_seq == 1`.
pub fn setup() -> (AuthoritativeServer, Welcome, Predictor) {
    let mut server = AuthoritativeServer::new(ServerConfig::default()).expect("server config");
    let welcome = join(&mut server, "alice");
    let first = snapshot_for(&mut server, welcome.client);
    let mut predictor = predictor_for(&welcome, &server);
    let report = predictor.on_snapshot(&first).expect("initial snapshot");
    assert_eq!(report.tick, 0);
    assert_eq!(report.acked_seq, 0);
    assert_eq!(report.pruned, 0);
    assert_eq!(report.replayed, 0);
    assert_eq!(report.predicted_center_mm, [0, 0, 0]);
    assert_eq!(report.correction_mm, [0, 0, 0]);
    (server, welcome, predictor)
}

/// Every observable piece of predictor state, for atomicity assertions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    /// [`Predictor::predicted_center_mm`].
    pub predicted: Option<[i64; 3]>,
    /// [`Predictor::authoritative_center_mm`].
    pub authoritative: Option<[i64; 3]>,
    /// [`Predictor::visual_center_mm`].
    pub visual: Option<[i64; 3]>,
    /// [`Predictor::correction_mm`].
    pub correction: [i64; 3],
    /// [`Predictor::next_seq`].
    pub next_seq: u64,
    /// [`Predictor::pending`] as `(seq, velocity)` pairs.
    pub pending: Vec<(u64, [i64; 3])>,
    /// [`Predictor::last_authoritative_tick`].
    pub last_tick: Option<u64>,
    /// [`Predictor::acked_seq`].
    pub acked_seq: Option<u64>,
}

/// Capture all observable predictor state.
pub fn state(predictor: &Predictor) -> State {
    State {
        predicted: predictor.predicted_center_mm(),
        authoritative: predictor.authoritative_center_mm(),
        visual: predictor.visual_center_mm(),
        correction: predictor.correction_mm(),
        next_seq: predictor.next_seq(),
        pending: predictor
            .pending()
            .iter()
            .map(|pending| (pending.seq, pending.velocity_mm_s))
            .collect(),
        last_tick: predictor.last_authoritative_tick(),
        acked_seq: predictor.acked_seq(),
    }
}

/// Pending `(seq, velocity)` pairs in queue order.
pub fn pending_pairs(predictor: &Predictor) -> Vec<(u64, [i64; 3])> {
    predictor
        .pending()
        .iter()
        .map(|pending| (pending.seq, pending.velocity_mm_s))
        .collect()
}
