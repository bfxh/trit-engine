//! Scene-server constants, `SceneServerConfig` and the input-handler hook types.
//!
//! Split out of `scene_server.rs` in round 107; same code, own module.

use super::*;

/// Default wall-clock interval between scheduled scene ticks: the 60 Hz
/// netcode fixed step (`16_666_666` ns).
pub const DEFAULT_SCENE_TICK_INTERVAL_NS: u64 = DEFAULT_FIXED_DT_NS;

/// Largest accepted wall-clock tick interval in nanoseconds (one hour).
///
/// Deterministic tests can set `tick_interval_ns` to this value to suspend
/// scheduled ticks while driving ticks explicitly with
/// [`SceneServerService::step_once`].
pub const MAX_SCENE_TICK_INTERVAL_NS: u64 = 3_600_000_000_000;

/// Default number of completed ticks a disconnected session is retained
/// (`lease_ticks`).
pub const DEFAULT_SCENE_LEASE_TICKS: u64 = 300;

/// Default maximum number of authenticated connections tracked by the scene
/// service.
pub const DEFAULT_SCENE_MAX_CONNECTIONS: usize = 64;

/// Default maximum number of scene sessions (online and leased).
pub const DEFAULT_SCENE_MAX_CLIENTS: usize = 64;

/// Default number of queued outbound scene frames per connection before the
/// connection is closed for backpressure.
pub const DEFAULT_SCENE_OUTBOX_CAPACITY: usize = 64;

/// Default number of replication snapshots kept by the snapshot history.
pub const DEFAULT_SCENE_HISTORY_CAPACITY: usize = 128;

pub(super) const EVENT_QUEUE_CAPACITY: usize = 1024;

pub(super) const MAX_CATCH_UP_TICKS: u64 = 16;

/// Static configuration of [`SceneServerService`].
///
/// Validate with [`SceneServerConfig::validate`]; [`SceneServerService::new`]
/// performs the same checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneServerConfig {
    /// Wall-clock interval between scheduled ticks driven by
    /// [`SceneServerService::poll`] and [`SceneServerService::run`], in
    /// nanoseconds; must be in `1..=MAX_SCENE_TICK_INTERVAL_NS` (one hour) and
    /// representable by `Instant`.
    ///
    /// The interval is independent of `SceneRuntime::fixed_dt_ns` (the runtime
    /// always steps by its own fixed step). For real-time pacing set it equal
    /// to the runtime's `fixed_dt_ns`; the default
    /// [`DEFAULT_SCENE_TICK_INTERVAL_NS`] is the 60 Hz netcode step
    /// (`16_666_666` ns). Deterministic tests can set a very large value and
    /// drive ticks with [`SceneServerService::step_once`].
    pub tick_interval_ns: u64,
    /// Number of completed ticks a session is retained after its connection is
    /// lost so the same authenticated identity can reconnect and resume it.
    ///
    /// `0` disables leases: a lost joined connection removes the session
    /// immediately. For `n > 0` the lease expires after the first successful
    /// runtime tick `T >= disconnected_at_tick + n`. Defaults to
    /// [`DEFAULT_SCENE_LEASE_TICKS`] (300, five seconds at 60 Hz).
    pub lease_ticks: u64,
    /// Maximum number of authenticated connections (joined or not) tracked at
    /// once. Excess authenticated connections are closed immediately and
    /// counted in [`SceneServiceReport::connections_rejected`].
    pub max_connections: usize,
    /// Maximum number of sessions (online and leased) the server holds. A
    /// fresh `Join` above this limit is refused with
    /// [`SceneRejectCode::ServerFull`]; resuming an existing session of the
    /// same identity is still allowed.
    pub max_clients: usize,
    /// Maximum number of outbound scene frames queued for one connection's
    /// worker. When the queue is full the connection is closed (applying the
    /// lease policy if it had joined) and counted in
    /// [`SceneServiceReport::backpressure_disconnects`].
    pub outbox_capacity: usize,
    /// Number of snapshots retained by the [`SnapshotHistory`] used as delta
    /// baselines; must be in `1..=MAX_HISTORY_CAPACITY` (1..=256). Defaults to
    /// [`DEFAULT_SCENE_HISTORY_CAPACITY`] (128).
    pub history_capacity: usize,
    /// Component filter applied when building replication snapshots from
    /// `runtime.scene()`.
    pub replication: ReplicationFilter,
    /// Optional area-of-interest configuration. When `None` every client
    /// receives every replicated entity (the original behavior).
    pub aoi: Option<SceneAoiConfig>,
    /// Optional per-client snapshot bandwidth budget. When `None` snapshots
    /// are never throttled.
    pub bandwidth: Option<SceneBandwidthBudget>,
    /// When `true`, accepted inputs are queued and applied in order at each
    /// tick through a [`SceneNetReplayRecorder`] so the session can be
    /// exported with [`SceneServerService::take_recording`]. When `false`
    /// (default) inputs are applied synchronously on receipt as before.
    pub recording: bool,
    /// Optional reliable UDP data-plane configuration. When `None` (default)
    /// every message travels over the TLS carrier.
    pub udp: Option<SceneUdpServerConfig>,
}

impl Default for SceneServerConfig {
    fn default() -> Self {
        Self {
            tick_interval_ns: DEFAULT_SCENE_TICK_INTERVAL_NS,
            lease_ticks: DEFAULT_SCENE_LEASE_TICKS,
            max_connections: DEFAULT_SCENE_MAX_CONNECTIONS,
            max_clients: DEFAULT_SCENE_MAX_CLIENTS,
            outbox_capacity: DEFAULT_SCENE_OUTBOX_CAPACITY,
            history_capacity: DEFAULT_SCENE_HISTORY_CAPACITY,
            replication: ReplicationFilter::All,
            aoi: None,
            bandwidth: None,
            recording: false,
            udp: None,
        }
    }
}

impl SceneServerConfig {
    /// Checks the configuration.
    ///
    /// Rejects `tick_interval_ns` outside `1..=MAX_SCENE_TICK_INTERVAL_NS`,
    /// zero `max_connections`, `max_clients` or `outbox_capacity`, and a
    /// `history_capacity` outside `1..=MAX_HISTORY_CAPACITY`. `lease_ticks`
    /// may be zero (leases disabled).
    pub fn validate(&self) -> Result<(), SceneNetError> {
        if self.tick_interval_ns == 0 || self.tick_interval_ns > MAX_SCENE_TICK_INTERVAL_NS {
            return Err(SceneNetError::Config(format!(
                "tick_interval_ns {} is outside 1..={MAX_SCENE_TICK_INTERVAL_NS}",
                self.tick_interval_ns
            )));
        }
        if Instant::now()
            .checked_add(Duration::from_nanos(self.tick_interval_ns))
            .is_none()
        {
            return Err(SceneNetError::Config(
                "tick_interval_ns is too large".to_owned(),
            ));
        }
        if self.max_connections == 0 {
            return Err(SceneNetError::Config(
                "max_connections must be non-zero".to_owned(),
            ));
        }
        if self.max_clients == 0 {
            return Err(SceneNetError::Config(
                "max_clients must be non-zero".to_owned(),
            ));
        }
        if self.outbox_capacity == 0 {
            return Err(SceneNetError::Config(
                "outbox_capacity must be non-zero".to_owned(),
            ));
        }
        if self.history_capacity == 0 || self.history_capacity > MAX_HISTORY_CAPACITY {
            return Err(SceneNetError::Config(format!(
                "history_capacity {} is outside 1..={MAX_HISTORY_CAPACITY}",
                self.history_capacity
            )));
        }
        if let Some(aoi) = &self.aoi {
            aoi.validate()?;
        }
        if let Some(bandwidth) = &self.bandwidth {
            bandwidth.validate()?;
        }
        if let Some(udp) = &self.udp {
            udp.validate()?;
        }
        Ok(())
    }
}

/// Handler that applies one validated client input to the authoritative
/// runtime.
///
/// The handler is called synchronously on the service thread while events are
/// drained (between ticks), exactly once per accepted input sequence, in
/// arrival order. It may edit `runtime.scene_mut()` and
/// `runtime.resources_mut()`; those edits are included in the next tick's
/// replication snapshot. Returning `Err(message)` refuses the input: the
/// session's `last_input_seq` is not advanced and the client receives
/// `CommandAck { accepted: false, error: Some(message) }` (the message is
/// truncated to [`MAX_SCENE_TEXT_BYTES`]). Any edits made before returning
/// `Err` are not rolled back by the service.
pub trait SceneInputHandler {
    /// Applies one input for `client` with sequence `seq` and `payload`.
    fn apply(
        &mut self,
        runtime: &mut SceneRuntime,
        client: SceneClientId,
        seq: u64,
        payload: &ComponentValue,
    ) -> Result<(), String>;
}

impl<F> SceneInputHandler for F
where
    F: FnMut(&mut SceneRuntime, SceneClientId, u64, &ComponentValue) -> Result<(), String>,
{
    fn apply(
        &mut self,
        runtime: &mut SceneRuntime,
        client: SceneClientId,
        seq: u64,
        payload: &ComponentValue,
    ) -> Result<(), String> {
        self(runtime, client, seq, payload)
    }
}

impl SceneInputHandler for Box<dyn SceneInputHandler> {
    fn apply(
        &mut self,
        runtime: &mut SceneRuntime,
        client: SceneClientId,
        seq: u64,
        payload: &ComponentValue,
    ) -> Result<(), String> {
        (**self).apply(runtime, client, seq, payload)
    }
}

/// Default input handler: stores each input payload as the runtime resource
/// `net.input.<client_id>`.
///
/// The resource name is built with `format!("net.input.{}", client.get())`,
/// which satisfies the resource-name rule (`[a-z0-9_.-]`, 1..=64 bytes).
/// Scene systems can read the value with
/// `ctx.resources.get("net.input.1")` on the next step. Resource insertion
/// errors (value validation or `MAX_RESOURCES`) are returned as handler
/// errors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResourceInputHandler;

impl ResourceInputHandler {
    /// Creates the default resource input handler.
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    /// Resource name used for one client (`net.input.<client_id>`).
    #[must_use]
    pub fn resource_name(client: SceneClientId) -> String {
        format!("net.input.{}", client.get())
    }
}

impl SceneInputHandler for ResourceInputHandler {
    fn apply(
        &mut self,
        runtime: &mut SceneRuntime,
        client: SceneClientId,
        _seq: u64,
        payload: &ComponentValue,
    ) -> Result<(), String> {
        let name = Self::resource_name(client);
        runtime
            .resources_mut()
            .insert(&name, payload.clone())
            .map(|_| ())
            .map_err(|error| format!("storing resource {name} failed: {error}"))
    }
}
