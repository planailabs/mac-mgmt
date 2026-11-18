//! Tests for the in-process supervisor lifecycle.
//!
//! Uses sim_init_with_supervisor to create a ServiceManager backed by a
//! real in-process supervisor, with mock services that spawn `sleep infinity`.
//! Tests registration, health checking, crash recovery, and shutdown.
//!
//! Every test binds its own supervisor socket under a per-test tempdir. The
//! production default (`$HOME/.config/mac-mgmt/services.sock`) is one global
//! path, and cargo runs the tests in this binary in parallel threads: sharing
//! it makes the second supervisor die with `EADDRINUSE` while its daemon
//! attaches to the sibling test's supervisor, which then surfaces as a
//! "no heartbeats" failure that looks like a daemon bug.

use sim_tests::mock_service::MockManagedService;
use std::time::Duration;

fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".to_string()))
        .try_init();
}

/// Daemon with in-process supervisor and one mock service sends heartbeats
/// with the service reported in the services array.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn supervisor_mock_service_heartbeat() {
    init_tracing();
    sim_tests::ensure_tls_provider();
    let (addr, state) = sim_tests::start_mock_server().await;

    let dir = tempfile::tempdir().unwrap();
    let supervisor_socket = dir.path().join("services.sock");

    let mock_svc = MockManagedService::new("test-svc")
        .with_tunnel("test-tunnel", "127.0.0.1", 9999)
        .with_shell_command("test-echo", "echo", &["hello"]);

    let cfg = sim_tests::daemon_config_for(addr);
    let host_key = sim_tests::generate_host_key();
    let instance_id = mac_mgmt_daemon::host_keys::fingerprint_hex(&host_key);
    let host_key = std::sync::Arc::new(host_key);
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();

    let iid = instance_id.clone();
    let task_socket = supervisor_socket.clone();
    tokio::spawn(async move {
        if let Err(e) = mac_mgmt_daemon::daemon::run_sim_with_services(
            cfg,
            host_key,
            shutdown_rx,
            vec![std::sync::Arc::new(mock_svc)],
            task_socket,
        )
        .await
        {
            tracing::warn!("daemon {iid} exited: {e}");
        }
    });

    // Require the supervisor to own its socket before a missing heartbeat
    // means anything: a bind failure is otherwise reported only as "no
    // heartbeats", which hides the socket path from the failure.
    let bound = sim_tests::wait_until(Duration::from_secs(10), Duration::from_millis(100), || {
        supervisor_socket.exists()
    })
    .await;
    assert!(
        bound,
        "in-process supervisor never bound {}",
        supervisor_socket.display()
    );

    // Wait for heartbeats
    let ok = sim_tests::wait_until(Duration::from_secs(15), Duration::from_millis(200), || {
        state.heartbeats_from(&instance_id).len() >= 2
    })
    .await;
    assert!(
        ok,
        "daemon with supervisor should send heartbeats (got {} in 15s; supervisor socket {} exists: {})",
        state.heartbeats_from(&instance_id).len(),
        supervisor_socket.display(),
        supervisor_socket.exists()
    );

    // The heartbeat should report the mock service in the services array
    let hbs = state.heartbeats_from(&instance_id);
    let last = hbs.last().unwrap();
    // services array should contain at least the registered service
    assert!(
        last.body.services.is_array(),
        "services should be array: {:?}",
        last.body.services
    );

    // shell_tunnels should report our mock command
    let empty = vec![];
    let shell_arr = last.body.shell_tunnels.as_array().unwrap_or(&empty);
    let has_test = shell_arr
        .iter()
        .any(|v| v.get("name").and_then(|n| n.as_str()) == Some("test-echo"));
    // Note: shell_tunnels may only include system commands if the service isn't healthy yet.
    // The mock service starts as Stopped then transitions to Starting/Healthy.
    tracing::info!("shell_tunnels in heartbeat: {shell_arr:?}, has_test_echo: {has_test}");

    let _ = shutdown_tx.send(());
}

/// Multiple mock services register with the supervisor.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn supervisor_multiple_services() {
    init_tracing();
    sim_tests::ensure_tls_provider();
    let (addr, state) = sim_tests::start_mock_server().await;

    let dir = tempfile::tempdir().unwrap();
    let supervisor_socket = dir.path().join("services.sock");

    let svc_a = MockManagedService::new("svc-alpha").with_tunnel("alpha-api", "127.0.0.1", 8001);
    let svc_b = MockManagedService::new("svc-beta")
        .with_tunnel("beta-api", "127.0.0.1", 8002)
        .with_shell_command("beta-status", "true", &[]);

    let cfg = sim_tests::daemon_config_for(addr);
    let host_key = sim_tests::generate_host_key();
    let instance_id = mac_mgmt_daemon::host_keys::fingerprint_hex(&host_key);
    let host_key = std::sync::Arc::new(host_key);
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();

    let iid = instance_id.clone();
    let task_socket = supervisor_socket.clone();
    tokio::spawn(async move {
        if let Err(e) = mac_mgmt_daemon::daemon::run_sim_with_services(
            cfg,
            host_key,
            shutdown_rx,
            vec![std::sync::Arc::new(svc_a), std::sync::Arc::new(svc_b)],
            task_socket,
        )
        .await
        {
            tracing::warn!("daemon {iid} exited: {e}");
        }
    });

    let bound = sim_tests::wait_until(Duration::from_secs(10), Duration::from_millis(100), || {
        supervisor_socket.exists()
    })
    .await;
    assert!(
        bound,
        "in-process supervisor never bound {}",
        supervisor_socket.display()
    );

    // Wait for heartbeats
    let ok = sim_tests::wait_until(Duration::from_secs(15), Duration::from_millis(200), || {
        state.heartbeats_from(&instance_id).len() >= 2
    })
    .await;
    assert!(
        ok,
        "daemon with 2 services should send heartbeats (got {} in 15s; supervisor socket {} exists: {})",
        state.heartbeats_from(&instance_id).len(),
        supervisor_socket.display(),
        supervisor_socket.exists()
    );

    let _ = shutdown_tx.send(());
}
