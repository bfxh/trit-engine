//! Headless authoritative generic-scene server (`trit-netserver`).
//!
//! Runs a real TCP+TLS accept loop + worker threads (`trit_secure`), the
//! deterministic `SceneRuntime`, `SceneServerService` replication/leases and
//! optional reliable UDP data plane, with:
//!
//! - configuration from a simple `key=value` file (`--config`) plus CLI flags;
//! - structured activity logging to stderr and an optional `--log-file`;
//! - JSON metrics snapshots written periodically and on shutdown
//!   (`--metrics-file`);
//! - graceful shutdown on `--max-ticks`, `--run-ms`, or the appearance of a
//!   `--shutdown-file` (checked between poll slices), closing every worker;
//! - multi-instance operation (`--instance` prefixes logs/metrics; each
//!   process binds its own `--bind` address and files).
//!
//! Usage: `trit-netserver --cert cert.pem --key key.pem --psk alice:<64 hex>
//! [--bind 127.0.0.1:7700] [--config server.cfg]`.

use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use trit_link::ServerConfig as LinkServerConfig;
use trit_netcode::DEFAULT_FIXED_DT_NS;
use trit_netsvc::{
    ReplicationFilter, ResourceInputHandler, SceneNetError, SceneServerConfig, SceneServerService,
    SceneServiceStats, SceneUdpServerConfig,
};
use trit_scene::{ComponentValue, Scene};
use trit_scene_runtime::{SceneRuntime, Stage, SystemContext, SystemError};
use trit_secure::{
    AuthStore, PasswordStore, RateLimitConfig, SecureConfig, SecureServer, ServerAuth,
    ServerIdentity, MAX_AUTH_FRAME_BYTES,
};

const USAGE: &str = "\
trit-netserver — headless authoritative TRIT generic-scene server

USAGE:
  trit-netserver --cert <pem> --key <pem> (--psk <user:hex64> | --password <user:pass>)... [OPTIONS]

AUTH:
  --cert <path>                 Server certificate chain PEM (required).
  --key <path>                  Server private key PEM (required).
  --psk <user:64hex>            PSK user (repeatable; 32-byte secret in hex).
  --password <user:password>    Password user (repeatable; 8..128 bytes).

NETWORK / SERVICE:
  --bind <addr>                 TLS listen address (default 127.0.0.1:0).
  --udp-bind <addr>             Optional direct reliable-UDP bind address.
  --instance <name>             Instance label for logs/metrics (default default).
  --lease-ticks <n>             Session lease length in ticks.
  --tick-interval-ns <n>        Authoritative tick interval in nanoseconds.
  --max-clients <n>             Maximum joined sessions.
  --max-connections <n>         Maximum tracked connections.
  --outbox-capacity <n>         Per-connection outbound queue capacity.
  --history-capacity <n>        Snapshot delta baseline history capacity (1..=256).
  --without <component>         Exclude a component from replication (repeatable).
  --record                      Record inputs as a trit-replay net replay (logging
                                only; recording is not exported by this binary).

LIFECYCLE / OBSERVABILITY:
  --config <path>               key=value config file (CLI flags override it).
  --log-file <path>             Append activity logs to this file (stderr always gets them).
  --metrics-file <path>         Write JSON metrics to this file.
  --metrics-interval-ms <n>     Periodic metrics interval (0 = shutdown only; default 0).
  --shutdown-file <path>        Exit gracefully when this file exists.
  --max-ticks <n>               Exit gracefully after n runtime ticks.
  --run-ms <n>                  Exit gracefully after n milliseconds.
  -h, --help                    Show this help.

CONFIG FILE KEYS (one per line, # comments):
  instance, bind, udp_bind, cert, key, psk, password, lease_ticks,
  tick_interval_ns, max_clients, max_connections, outbox_capacity,
  history_capacity, without, record, log_file, metrics_file,
  metrics_interval_ms, shutdown_file, max_ticks, run_ms
";

#[derive(Clone)]
struct Options {
    instance: String,
    bind: String,
    udp_bind: Option<String>,
    cert: Option<PathBuf>,
    key: Option<PathBuf>,
    psk: Vec<(String, [u8; 32])>,
    passwords: Vec<(String, String)>,
    lease_ticks: Option<u64>,
    tick_interval_ns: Option<u64>,
    max_clients: Option<usize>,
    max_connections: Option<usize>,
    outbox_capacity: Option<usize>,
    history_capacity: Option<usize>,
    without: Vec<String>,
    record: bool,
    log_file: Option<PathBuf>,
    metrics_file: Option<PathBuf>,
    metrics_interval_ms: u64,
    shutdown_file: Option<PathBuf>,
    max_ticks: Option<u64>,
    run_ms: Option<u64>,
    help: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            instance: "default".to_owned(),
            bind: "127.0.0.1:0".to_owned(),
            udp_bind: None,
            cert: None,
            key: None,
            psk: Vec::new(),
            passwords: Vec::new(),
            lease_ticks: None,
            tick_interval_ns: None,
            max_clients: None,
            max_connections: None,
            outbox_capacity: None,
            history_capacity: None,
            without: Vec::new(),
            record: false,
            log_file: None,
            metrics_file: None,
            metrics_interval_ms: 0,
            shutdown_file: None,
            max_ticks: None,
            run_ms: None,
            help: false,
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("trit-netserver: error: {message}");
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let options = parse_options(&args)?;
    if options.help {
        print!("{USAGE}");
        return Ok(());
    }
    validate_options(&options)?;

    let cert_pem = fs::read_to_string(options.cert.as_ref().expect("validated cert"))
        .map_err(|error| format!("reading certificate: {error}"))?;
    let key_pem = fs::read_to_string(options.key.as_ref().expect("validated key"))
        .map_err(|error| format!("reading private key: {error}"))?;
    let identity = ServerIdentity::from_pem(&cert_pem, &key_pem)
        .map_err(|error| format!("invalid server identity: {error}"))?;

    let mut psk_store = AuthStore::new();
    for (user, secret) in &options.psk {
        psk_store
            .insert(user, *secret)
            .map_err(|error| format!("PSK user {user:?}: {error}"))?;
    }
    let mut password_store =
        PasswordStore::new().map_err(|error| format!("password store: {error}"))?;
    for (user, password) in &options.passwords {
        password_store
            .set_password(user, password)
            .map_err(|error| format!("password user {user:?}: {error}"))?;
    }
    let auth = match (options.psk.is_empty(), options.passwords.is_empty()) {
        (false, true) => ServerAuth::psk(psk_store),
        (true, false) => ServerAuth::password(password_store),
        (false, false) => ServerAuth::psk_or_password(psk_store, password_store),
        (true, true) => return Err("at least one --psk or --password is required".to_owned()),
    };

    let secure_config = SecureConfig {
        handshake_timeout: Duration::from_secs(5),
        io_timeout: Duration::from_millis(25),
        max_auth_frame_bytes: MAX_AUTH_FRAME_BYTES,
        limits: LinkServerConfig::default().outbound_limits(),
        rate_limit: RateLimitConfig::default(),
    };
    let secure = SecureServer::bind_with_auth(&options.bind, identity, auth, secure_config)
        .map_err(|error| format!("binding {}: {error}", options.bind))?;

    let mut runtime = build_runtime()?;
    let config = build_server_config(&mut runtime, &options)?;
    let mut log = Logger::new(&options.instance, options.log_file.as_deref())?;
    let mut server = SceneServerService::new(
        secure,
        runtime,
        config,
        Box::new(ResourceInputHandler::new()),
    )
    .map_err(|error| format!("starting scene service: {error}"))?;
    let addr = server
        .local_addr()
        .map_err(|error| format!("reading local address: {error}"))?;
    log.info(
        "listening",
        &format!(
            "addr={addr} udp={} lease_ticks={} tick_interval_ns={} max_clients={} max_connections={} record={} without={}",
            server
                .udp_local_addr()
                .map_or_else(|| "none".to_owned(), |address| address.to_string()),
            options.lease_ticks.unwrap_or(server.config().lease_ticks),
            options
                .tick_interval_ns
                .unwrap_or(server.config().tick_interval_ns),
            options.max_clients.unwrap_or(server.config().max_clients),
            options
                .max_connections
                .unwrap_or(server.config().max_connections),
            options.record || server.config().recording,
            if options.without.is_empty() {
                "none".to_owned()
            } else {
                options.without.join(",")
            }
        ),
    );

    let start = Instant::now();
    let mut last_metrics = Instant::now();
    let mut last_activity_log = Instant::now();
    let mut pending_activity = 0u64;
    let reason = 'serve: loop {
        if let Some(path) = &options.shutdown_file {
            if path.exists() {
                break 'serve "shutdown-file";
            }
        }
        if let Some(max_ticks) = options.max_ticks {
            if server.current_tick() >= max_ticks {
                break 'serve "max-ticks";
            }
        }
        if let Some(run_ms) = options.run_ms {
            if start.elapsed() >= Duration::from_millis(run_ms) {
                break 'serve "run-ms";
            }
        }
        let report = match server.poll(Duration::from_millis(5)) {
            Ok(report) => report,
            Err(SceneNetError::Closed) => break 'serve "closed",
            Err(error) => return Err(format!("service poll failed: {error}")),
        };
        let activity = report.accepted
            + report.joins
            + report.reconnects
            + report.inputs
            + report.disconnected
            + report.errors
            + report.handler_failures
            + report.policy_rejects
            + report.auth_failures
            + report.ticks;
        pending_activity = pending_activity.saturating_add(activity);
        if pending_activity > 0 && last_activity_log.elapsed() >= Duration::from_millis(100) {
            let stats = server.stats();
            log.info(
                "activity",
                &format!(
                    "tick={} joins={} reconnects={} inputs={} leases={} snapshots={} errors={} policy_rejects={}",
                    server.current_tick(),
                    stats.joins,
                    stats.reconnects,
                    stats.inputs,
                    stats.leases_created,
                    stats.snapshots_sent,
                    stats.errors,
                    stats.policy_rejects
                ),
            );
            pending_activity = 0;
            last_activity_log = Instant::now();
        }
        if let Some(path) = &options.metrics_file {
            if options.metrics_interval_ms > 0
                && last_metrics.elapsed() >= Duration::from_millis(options.metrics_interval_ms)
            {
                let json = metrics_json(&options.instance, addr, false, None, &server);
                write_metrics(path, &json)?;
                last_metrics = Instant::now();
            }
        }
    };

    let stats = server
        .shutdown()
        .map_err(|error| format!("graceful shutdown failed: {error}"))?;
    if let Some(path) = &options.metrics_file {
        let json = metrics_json(&options.instance, addr, true, Some(reason), &server);
        write_metrics(path, &json)?;
    }
    log.info(
        "shutdown",
        &format!(
            "reason={reason} ticks={} joins={} inputs={} snapshots={} errors={}",
            stats.ticks, stats.joins, stats.inputs, stats.snapshots_sent, stats.errors
        ),
    );
    println!(
        "trit-netserver instance={} addr={} reason={} ticks={} joins={} inputs={} snapshots={} closed=true",
        options.instance,
        addr,
        reason,
        stats.ticks,
        stats.joins,
        stats.inputs,
        stats.snapshots_sent
    );
    Ok(())
}

fn validate_options(options: &Options) -> Result<(), String> {
    if options.cert.is_none() {
        return Err("--cert is required".to_owned());
    }
    if options.key.is_none() {
        return Err("--key is required".to_owned());
    }
    if options.psk.is_empty() && options.passwords.is_empty() {
        return Err("at least one --psk or --password is required".to_owned());
    }
    if let Some(bind) = &options.udp_bind {
        bind.parse::<SocketAddr>()
            .map_err(|error| format!("invalid --udp-bind {bind:?}: {error}"))?;
    }
    if options.instance.is_empty() {
        return Err("--instance must not be empty".to_owned());
    }
    Ok(())
}

fn build_runtime() -> Result<SceneRuntime, String> {
    let mut scene = Scene::new();
    let root = scene
        .spawn_named("headless_root")
        .map_err(|error| format!("building scene: {error}"))?;
    scene
        .set_component(root, "server.ready", ComponentValue::Bool(true))
        .map_err(|error| format!("building scene: {error}"))?;
    scene
        .set_component(root, "server.tick", ComponentValue::Int(0))
        .map_err(|error| format!("building scene: {error}"))?;
    let mut runtime = SceneRuntime::new(scene, DEFAULT_FIXED_DT_NS)
        .map_err(|error| format!("creating scene runtime: {error}"))?;
    runtime
        .schedule_mut()
        .add_system(
            Stage::PostUpdate,
            "headless_tick",
            Box::new(
                move |context: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let tick = context.time.tick.saturating_add(1).min(i64::MAX as u64) as i64;
                    context
                        .scene
                        .set_component(root, "server.tick", ComponentValue::Int(tick))?;
                    Ok(())
                },
            ),
        )
        .map_err(|error| format!("adding headless tick system: {error}"))?;
    Ok(runtime)
}

fn build_server_config(
    runtime: &mut SceneRuntime,
    options: &Options,
) -> Result<SceneServerConfig, String> {
    let mut config = SceneServerConfig::default();
    if let Some(lease_ticks) = options.lease_ticks {
        config.lease_ticks = lease_ticks;
    }
    if let Some(tick_interval_ns) = options.tick_interval_ns {
        config.tick_interval_ns = tick_interval_ns;
    }
    if let Some(max_clients) = options.max_clients {
        config.max_clients = max_clients;
    }
    if let Some(max_connections) = options.max_connections {
        config.max_connections = max_connections;
    }
    if let Some(outbox_capacity) = options.outbox_capacity {
        config.outbox_capacity = outbox_capacity;
    }
    if let Some(history_capacity) = options.history_capacity {
        config.history_capacity = history_capacity;
    }
    if !options.without.is_empty() {
        config.replication = ReplicationFilter::without(options.without.clone())
            .map_err(|error| format!("invalid --without filter: {error}"))?;
    }
    config.recording = options.record;
    if let Some(bind) = &options.udp_bind {
        let address: SocketAddr = bind
            .parse()
            .map_err(|error| format!("invalid --udp-bind {bind:?}: {error}"))?;
        config.udp = Some(SceneUdpServerConfig::direct(address));
    }
    config
        .validate()
        .map_err(|error| format!("invalid server configuration: {error}"))?;
    // Touch the runtime so an invalid runtime creation would fail before bind.
    let _ = runtime.time().tick;
    Ok(config)
}

fn metrics_json(
    instance: &str,
    addr: SocketAddr,
    closed: bool,
    reason: Option<&str>,
    server: &SceneServerService,
) -> String {
    let stats: SceneServiceStats = server.stats();
    let reason = match reason {
        Some(reason) => format!("\"{}\"", json_escape(reason)),
        None => "null".to_owned(),
    };
    let last_error = match server.last_error() {
        Some(error) => format!("\"{}\"", json_escape(error)),
        None => "null".to_owned(),
    };
    format!(
        "{{\n  \"instance\": \"{}\",\n  \"addr\": \"{}\",\n  \"closed\": {},\n  \"reason\": {},\n  \"current_tick\": {},\n  \"clients\": {},\n  \"leases\": {},\n  \"ticks\": {},\n  \"joins\": {},\n  \"reconnects\": {},\n  \"accepted\": {},\n  \"auth_failures\": {},\n  \"inputs\": {},\n  \"command_acks\": {},\n  \"rejects\": {},\n  \"policy_rejects\": {},\n  \"handler_failures\": {},\n  \"bad_frames\": {},\n  \"errors\": {},\n  \"tick_failures\": {},\n  \"disconnected\": {},\n  \"snapshots_sent\": {},\n  \"snapshot_full\": {},\n  \"snapshot_delta\": {},\n  \"snapshots_throttled\": {},\n  \"bandwidth_bytes_sent\": {},\n  \"bandwidth_bytes_throttled\": {},\n  \"acks\": {},\n  \"request_full\": {},\n  \"leases_created\": {},\n  \"leases_expired\": {},\n  \"leaves\": {},\n  \"connections_rejected\": {},\n  \"backpressure_disconnects\": {},\n  \"udp_enabled\": {},\n  \"udp_packets_sent\": {},\n  \"udp_packets_received\": {},\n  \"udp_messages_sent\": {},\n  \"udp_messages_received\": {},\n  \"udp_fallbacks\": {},\n  \"last_error\": {}\n}}\n",
        json_escape(instance),
        addr,
        closed,
        reason,
        server.current_tick(),
        server.online_clients().len(),
        server.lease_count(),
        stats.ticks,
        stats.joins,
        stats.reconnects,
        stats.accepted,
        stats.auth_failures,
        stats.inputs,
        stats.command_acks,
        stats.rejects,
        stats.policy_rejects,
        stats.handler_failures,
        stats.bad_frames,
        stats.errors,
        stats.tick_failures,
        stats.disconnected,
        stats.snapshots_sent,
        stats.snapshot_full,
        stats.snapshot_delta,
        stats.snapshots_throttled,
        stats.bandwidth_bytes_sent,
        stats.bandwidth_bytes_throttled,
        stats.acks,
        stats.request_full,
        stats.leases_created,
        stats.leases_expired,
        stats.leaves,
        stats.connections_rejected,
        stats.backpressure_disconnects,
        stats.udp_enabled,
        stats.udp_packets_sent,
        stats.udp_packets_received,
        stats.udp_messages_sent,
        stats.udp_messages_received,
        stats.udp_fallbacks,
        last_error
    )
}

fn json_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            character if character.is_control() => {
                out.push_str(&format!("\\u{:04x}", character as u32));
            }
            character => out.push(character),
        }
    }
    out
}

fn write_metrics(path: &Path, json: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("creating metrics directory: {error}"))?;
        }
    }
    fs::write(path, json).map_err(|error| format!("writing metrics {}: {error}", path.display()))
}

struct Logger {
    instance: String,
    file: Option<File>,
}

impl Logger {
    fn new(instance: &str, path: Option<&Path>) -> Result<Self, String> {
        let file = match path {
            Some(path) => {
                if let Some(parent) = path.parent() {
                    if !parent.as_os_str().is_empty() {
                        fs::create_dir_all(parent)
                            .map_err(|error| format!("creating log directory: {error}"))?;
                    }
                }
                Some(
                    OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(path)
                        .map_err(|error| format!("opening log file {}: {error}", path.display()))?,
                )
            }
            None => None,
        };
        Ok(Self {
            instance: instance.to_owned(),
            file,
        })
    }

    fn info(&mut self, event: &str, details: &str) {
        let line = format!(
            "[trit-netserver {}] event={event} {details}\n",
            self.instance
        );
        eprint!("{line}");
        if let Some(file) = self.file.as_mut() {
            let _ = file.write_all(line.as_bytes());
            let _ = file.flush();
        }
    }
}

fn parse_options(args: &[String]) -> Result<Options, String> {
    let mut options = Options::default();
    // Config files are loaded first so explicit CLI flags override them.
    let pairs = collect_pairs(args)?;
    for (flag, value) in &pairs {
        if flag == "config" {
            let path = value
                .as_deref()
                .ok_or_else(|| "--config requires a path".to_owned())?;
            load_config(&mut options, Path::new(path))?;
        }
    }
    for (flag, value) in &pairs {
        if flag == "config" {
            continue;
        }
        apply_option(&mut options, flag, value.as_deref())?;
    }
    Ok(options)
}

fn collect_pairs(args: &[String]) -> Result<Vec<(String, Option<String>)>, String> {
    let mut pairs = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if !arg.starts_with("--") && arg != "-h" {
            return Err(format!("unexpected argument {arg:?}"));
        }
        if arg == "-h" {
            pairs.push(("help".to_owned(), None));
            index += 1;
            continue;
        }
        let body = &arg[2..];
        let (flag, inline) = match body.split_once('=') {
            Some((flag, value)) => (flag, Some(value.to_owned())),
            None => (body, None),
        };
        let flag = flag.replace('_', "-");
        if matches!(flag.as_str(), "help" | "record") {
            if inline.is_some() {
                return Err(format!("--{flag} takes no value"));
            }
            pairs.push((flag, None));
            index += 1;
            continue;
        }
        let takes_value = matches!(
            flag.as_str(),
            "config"
                | "instance"
                | "bind"
                | "udp-bind"
                | "cert"
                | "key"
                | "psk"
                | "password"
                | "lease-ticks"
                | "tick-interval-ns"
                | "max-clients"
                | "max-connections"
                | "outbox-capacity"
                | "history-capacity"
                | "without"
                | "log-file"
                | "metrics-file"
                | "metrics-interval-ms"
                | "shutdown-file"
                | "max-ticks"
                | "run-ms"
        );
        if !takes_value {
            return Err(format!("unknown option --{flag}"));
        }
        let value = match inline {
            Some(value) => value,
            None => {
                index += 1;
                args.get(index)
                    .cloned()
                    .ok_or_else(|| format!("--{flag} requires a value"))?
            }
        };
        pairs.push((flag, Some(value)));
        index += 1;
    }
    Ok(pairs)
}

fn require_value<'a>(flag: &str, value: Option<&'a str>) -> Result<&'a str, String> {
    value.ok_or_else(|| format!("--{flag} requires a value"))
}

fn apply_option(options: &mut Options, flag: &str, value: Option<&str>) -> Result<(), String> {
    match flag {
        "help" => options.help = true,
        "record" => {
            options.record = match value {
                Some(text) => match text {
                    "true" | "1" | "yes" | "on" => true,
                    "false" | "0" | "no" | "off" => false,
                    other => return Err(format!("--record: invalid boolean {other:?}")),
                },
                None => true,
            };
        }
        "instance" => options.instance = require_value(flag, value)?.to_owned(),
        "bind" => options.bind = require_value(flag, value)?.to_owned(),
        "udp-bind" => options.udp_bind = Some(require_value(flag, value)?.to_owned()),
        "cert" => options.cert = Some(PathBuf::from(require_value(flag, value)?)),
        "key" => options.key = Some(PathBuf::from(require_value(flag, value)?)),
        "psk" => options.psk.push(parse_psk(require_value(flag, value)?)?),
        "password" => options
            .passwords
            .push(parse_password(require_value(flag, value)?)?),
        "lease-ticks" => options.lease_ticks = Some(parse_u64(flag, require_value(flag, value)?)?),
        "tick-interval-ns" => {
            options.tick_interval_ns = Some(parse_u64(flag, require_value(flag, value)?)?)
        }
        "max-clients" => {
            options.max_clients = Some(parse_usize(flag, require_value(flag, value)?)?)
        }
        "max-connections" => {
            options.max_connections = Some(parse_usize(flag, require_value(flag, value)?)?)
        }
        "outbox-capacity" => {
            options.outbox_capacity = Some(parse_usize(flag, require_value(flag, value)?)?)
        }
        "history-capacity" => {
            options.history_capacity = Some(parse_usize(flag, require_value(flag, value)?)?)
        }
        "without" => options.without.push(require_value(flag, value)?.to_owned()),
        "log-file" => options.log_file = Some(PathBuf::from(require_value(flag, value)?)),
        "metrics-file" => options.metrics_file = Some(PathBuf::from(require_value(flag, value)?)),
        "metrics-interval-ms" => {
            options.metrics_interval_ms = parse_u64(flag, require_value(flag, value)?)?
        }
        "shutdown-file" => options.shutdown_file = Some(PathBuf::from(require_value(flag, value)?)),
        "max-ticks" => options.max_ticks = Some(parse_u64(flag, require_value(flag, value)?)?),
        "run-ms" => options.run_ms = Some(parse_u64(flag, require_value(flag, value)?)?),
        other => return Err(format!("unknown option --{other}")),
    }
    Ok(())
}

fn load_config(options: &mut Options, path: &Path) -> Result<(), String> {
    let text = fs::read_to_string(path)
        .map_err(|error| format!("reading config {}: {error}", path.display()))?;
    for (index, raw) in text.lines().enumerate() {
        let line_no = index + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line.split_once('=').ok_or_else(|| {
            format!(
                "config {} line {line_no}: expected key=value",
                path.display()
            )
        })?;
        let flag = key.trim().replace('_', "-");
        apply_option(options, &flag, Some(value.trim()))
            .map_err(|error| format!("config {} line {line_no}: {error}", path.display()))?;
    }
    Ok(())
}

fn parse_psk(value: &str) -> Result<(String, [u8; 32]), String> {
    let (user, hex) = value
        .split_once(':')
        .ok_or_else(|| format!("--psk expects user:64hex, got {value:?}"))?;
    if user.is_empty() {
        return Err("--psk user must not be empty".to_owned());
    }
    if hex.len() != 64 {
        return Err(format!(
            "--psk secret for {user:?} must be 64 hex characters, got {}",
            hex.len()
        ));
    }
    let mut secret = [0u8; 32];
    for (index, byte) in secret.iter_mut().enumerate() {
        let pair = &hex[index * 2..index * 2 + 2];
        *byte = u8::from_str_radix(pair, 16)
            .map_err(|_| format!("--psk secret for {user:?} is not valid hex"))?;
    }
    Ok((user.to_owned(), secret))
}

fn parse_password(value: &str) -> Result<(String, String), String> {
    let (user, password) = value
        .split_once(':')
        .ok_or_else(|| "--password expects user:password".to_owned())?;
    if user.is_empty() || password.is_empty() {
        return Err("--password expects a non-empty user and password".to_owned());
    }
    Ok((user.to_owned(), password.to_owned()))
}

fn parse_u64(flag: &str, value: &str) -> Result<u64, String> {
    value
        .parse::<u64>()
        .map_err(|error| format!("--{flag}: invalid unsigned integer {value:?}: {error}"))
}

fn parse_usize(flag: &str, value: &str) -> Result<usize, String> {
    value
        .parse::<usize>()
        .map_err(|error| format!("--{flag}: invalid unsigned integer {value:?}: {error}"))
}
