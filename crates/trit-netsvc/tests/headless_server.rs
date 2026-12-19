//! End-to-end tests of the `trit-netserver` headless server binary: config
//! file + CLI overrides, real TLS clients, multi-instance isolation, metrics,
//! logs, graceful shutdown via shutdown-file and max-ticks.

mod common;
mod scene_common;

use std::fs::{self, File};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use common::{connector_for, psk_auth, test_identity, TestIdentity};
use scene_common::scene_client_config;
use trit_netsvc::SceneClientService;

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let base = PathBuf::from("D:/tmp");
        fs::create_dir_all(&base).expect("create D:/tmp");
        let path = base.join(format!(
            "trit-netserver-test-{tag}-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("create test temp dir");
        Self(path)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn child_mut(&mut self) -> &mut Child {
        self.0.as_mut().expect("child present")
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn wait_exit(child: &mut ChildGuard, limit: Duration) -> ExitStatus {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.child_mut().try_wait().expect("try_wait") {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "trit-netserver did not exit within {limit:?}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn free_loopback_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind probe");
    listener.local_addr().expect("probe addr").port()
}

fn server_bin() -> &'static str {
    env!("CARGO_BIN_EXE_trit-netserver")
}

fn connect_with_retry(
    id: &TestIdentity,
    addr: std::net::SocketAddr,
    limit: Duration,
) -> SceneClientService {
    let deadline = Instant::now() + limit;
    loop {
        match SceneClientService::connect(
            connector_for(id),
            addr,
            "alice",
            psk_auth("alice", common::SECRET_A),
            scene_client_config(None),
        ) {
            Ok(client) => return client,
            Err(error) => {
                assert!(
                    Instant::now() < deadline,
                    "could not connect to headless server at {addr}: {error}"
                );
                thread::sleep(Duration::from_millis(15));
            }
        }
    }
}

fn json_number(json: &str, key: &str) -> u64 {
    let needle = format!("\"{key}\": ");
    let start = json
        .find(&needle)
        .unwrap_or_else(|| panic!("metrics missing {key}:\n{json}"))
        + needle.len();
    let rest = &json[start..];
    let end = rest
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end]
        .parse()
        .unwrap_or_else(|error| panic!("metrics {key} is not a number: {error}\n{json}"))
}

fn write_identity(dir: &TempDir, id: &TestIdentity) -> (PathBuf, PathBuf) {
    let cert = dir.join("cert.pem");
    let key = dir.join("key.pem");
    fs::write(&cert, &id.cert_pem).expect("write cert");
    fs::write(&key, &id.key_pem).expect("write key");
    (cert, key)
}

fn psk_hex() -> String {
    "a1".repeat(32)
}

#[test]
fn help_and_configuration_errors_are_explicit() {
    let help = Command::new(server_bin())
        .arg("--help")
        .output()
        .expect("run --help");
    assert!(help.status.success());
    let stdout = String::from_utf8_lossy(&help.stdout);
    assert!(stdout.contains("USAGE:"), "{stdout}");
    assert!(stdout.contains("--shutdown-file"), "{stdout}");

    // Missing certificate/key/auth is a usage error (exit code 2).
    let bad = Command::new(server_bin())
        .args(["--psk", &format!("alice:{}", psk_hex())])
        .output()
        .expect("run invalid args");
    assert_eq!(bad.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("--cert is required"));

    let unknown = Command::new(server_bin())
        .arg("--definitely-not-a-flag")
        .output()
        .expect("run unknown flag");
    assert_eq!(unknown.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("unknown option"));
}

#[test]
fn two_instances_run_concurrently_and_shut_down_gracefully() {
    let dir = TempDir::new("multi");
    let id = test_identity();
    let (cert, key) = write_identity(&dir, &id);

    // Instance A: everything from a config file except `--instance`, which the
    // CLI overrides. Stops when the shutdown file appears.
    let port_a = free_loopback_port();
    let addr_a = format!("127.0.0.1:{port_a}");
    let metrics_a = dir.join("a-metrics.json");
    let log_a = dir.join("a.log");
    let stdout_a = dir.join("a.stdout");
    let stderr_a = dir.join("a.stderr");
    let shutdown_a = dir.join("a.shutdown");
    let config_a = dir.join("a.cfg");
    fs::write(
        &config_a,
        format!(
            "# instance A\n\
             instance=config-name-ignored\n\
             bind={addr_a}\n\
             cert={}\n\
             key={}\n\
             psk=alice:{}\n\
             lease_ticks=100\n\
             tick_interval_ns=10000000\n\
             history_capacity=32\n\
             metrics_file={}\n\
             log_file={}\n\
             shutdown_file={}\n",
            cert.display(),
            key.display(),
            psk_hex(),
            metrics_a.display(),
            log_a.display(),
            shutdown_a.display()
        ),
    )
    .expect("write config a");
    let child_a = Command::new(server_bin())
        .args(["--config", config_a.to_str().unwrap(), "--instance", "a"])
        .stdout(Stdio::from(File::create(&stdout_a).unwrap()))
        .stderr(Stdio::from(File::create(&stderr_a).unwrap()))
        .spawn()
        .expect("spawn instance a");
    let mut a = ChildGuard::new(child_a);

    // Instance B: CLI-only configuration; stops by itself after max ticks.
    let port_b = free_loopback_port();
    let addr_b = format!("127.0.0.1:{port_b}");
    let metrics_b = dir.join("b-metrics.json");
    let log_b = dir.join("b.log");
    let stdout_b = dir.join("b.stdout");
    let stderr_b = dir.join("b.stderr");
    let child_b = Command::new(server_bin())
        .args([
            "--instance",
            "b",
            "--bind",
            &addr_b,
            "--cert",
            cert.to_str().unwrap(),
            "--key",
            key.to_str().unwrap(),
            "--psk",
            &format!("alice:{}", psk_hex()),
            "--tick-interval-ns",
            "5000000",
            "--max-ticks",
            "120",
            "--metrics-file",
            metrics_b.to_str().unwrap(),
            "--log-file",
            log_b.to_str().unwrap(),
        ])
        .stdout(Stdio::from(File::create(&stdout_b).unwrap()))
        .stderr(Stdio::from(File::create(&stderr_b).unwrap()))
        .spawn()
        .expect("spawn instance b");
    let mut b = ChildGuard::new(child_b);

    // Both instances accept real TLS scene clients concurrently.
    let addr_a: std::net::SocketAddr = addr_a.parse().unwrap();
    let addr_b: std::net::SocketAddr = addr_b.parse().unwrap();
    let mut client_a = connect_with_retry(&id, addr_a, Duration::from_secs(8));
    let mut client_b = connect_with_retry(&id, addr_b, Duration::from_secs(8));

    // Send input to each instance and wait for the command ack over the wire.
    assert_eq!(
        client_a
            .send_input(trit_scene::ComponentValue::Int(5))
            .unwrap(),
        1
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let _ = client_a.poll(Duration::from_millis(10)).unwrap();
        if client_a
            .last_command_ack()
            .is_some_and(|ack| ack.seq == 1 && ack.accepted)
        {
            break;
        }
        assert!(Instant::now() < deadline, "no command ack from instance a");
    }
    assert_eq!(
        client_b
            .send_input(trit_scene::ComponentValue::Int(7))
            .unwrap(),
        1
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let _ = client_b.poll(Duration::from_millis(10)).unwrap();
        if client_b
            .last_command_ack()
            .is_some_and(|ack| ack.seq == 1 && ack.accepted)
        {
            break;
        }
        assert!(Instant::now() < deadline, "no command ack from instance b");
    }
    assert_eq!(client_a.last_reject(), None);
    assert_eq!(client_b.last_reject(), None);

    // A: graceful shutdown through the shutdown file.
    fs::write(&shutdown_a, b"stop").expect("write shutdown file");
    let status_a = wait_exit(&mut a, Duration::from_secs(8));
    assert!(status_a.success(), "instance a exit: {status_a:?}");
    let metrics_a_text = fs::read_to_string(&metrics_a).expect("metrics a");
    assert!(
        metrics_a_text.contains("\"instance\": \"a\""),
        "{metrics_a_text}"
    );
    assert!(
        metrics_a_text.contains("\"closed\": true"),
        "{metrics_a_text}"
    );
    assert!(
        metrics_a_text.contains("\"reason\": \"shutdown-file\""),
        "{metrics_a_text}"
    );
    assert_eq!(json_number(&metrics_a_text, "joins"), 1);
    assert_eq!(json_number(&metrics_a_text, "inputs"), 1);
    assert_eq!(json_number(&metrics_a_text, "command_acks"), 1);
    assert!(json_number(&metrics_a_text, "snapshots_sent") >= 1);
    assert!(json_number(&metrics_a_text, "ticks") >= 1);
    assert_eq!(json_number(&metrics_a_text, "clients"), 0);
    let log_a_text = fs::read_to_string(&log_a).expect("log a");
    assert!(
        log_a_text.contains("[trit-netserver a] event=listening"),
        "{log_a_text}"
    );
    assert!(log_a_text.contains("event=shutdown"), "{log_a_text}");
    assert!(log_a_text.contains("reason=shutdown-file"), "{log_a_text}");
    let stdout_a_text = fs::read_to_string(&stdout_a).expect("stdout a");
    assert!(stdout_a_text.contains("instance=a"), "{stdout_a_text}");
    assert!(stdout_a_text.contains("closed=true"), "{stdout_a_text}");

    // B: graceful exit by itself after max ticks.
    let status_b = wait_exit(&mut b, Duration::from_secs(8));
    assert!(status_b.success(), "instance b exit: {status_b:?}");
    let metrics_b_text = fs::read_to_string(&metrics_b).expect("metrics b");
    assert!(
        metrics_b_text.contains("\"instance\": \"b\""),
        "{metrics_b_text}"
    );
    assert!(
        metrics_b_text.contains("\"closed\": true"),
        "{metrics_b_text}"
    );
    assert!(
        metrics_b_text.contains("\"reason\": \"max-ticks\""),
        "{metrics_b_text}"
    );
    assert_eq!(json_number(&metrics_b_text, "joins"), 1);
    assert_eq!(json_number(&metrics_b_text, "inputs"), 1);
    assert!(json_number(&metrics_b_text, "ticks") >= 120);
    let log_b_text = fs::read_to_string(&log_b).expect("log b");
    assert!(
        log_b_text.contains("[trit-netserver b] event=listening"),
        "{log_b_text}"
    );
    assert!(log_b_text.contains("reason=max-ticks"), "{log_b_text}");
    // Instance A's files were not touched by instance B.
    let log_a_after = fs::read_to_string(&log_a).expect("log a after");
    assert!(!log_a_after.contains("[trit-netserver b]"));
    // Clients can be closed cleanly after the servers exited.
    let _ = client_a.disconnect();
    let _ = client_b.disconnect();
}
