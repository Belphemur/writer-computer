//! What Git needs of the user, said in the control rooms (`git.sync-attention`). That it is told once
//! per state is Git's own (`serve::git_tests`); here is what a room gets of it.

use super::core::config::GatewayConfig;
use super::core::test_support::{pair_alice, Harness};
use super::*;

const BOB: &str = "@bob:m.example";

/// A runtime whose worker never runs: the test makes each pass itself.
fn runtime_over(h: Harness) -> (Arc<GatewayRuntime>, Arc<Mutex<Engine>>, tempfile::TempDir) {
    let Harness { engine, data, .. } = h;
    let root = data.path().canonicalize().unwrap();
    let settings =
        crate::config::Settings::new_with_schema(root.clone(), crate::features::HostKind::Host)
            .unwrap();
    let host = crate::serve::ServeHost::new(root.clone(), root.clone(), settings).unwrap();
    let engine = Arc::new(Mutex::new(engine));
    let rt = Arc::new(GatewayRuntime {
        host: host.clone_host(),
        spawner: Spawner::detached(),
        pump_lock: Mutex::new(()),
        cancelled: AtomicBool::new(false),
        login_lock: Mutex::new(()),
        queue: Arc::default(),
        attention: Mutex::default(),
        reconcile_pending: AtomicBool::new(false),
        clock: Arc::new(|| 10),
        worker_starts: AtomicU64::new(0),
        inner: Mutex::new(RuntimeInner {
            label: crate::serve::SERVE_LABEL.to_string(),
            root: Some(root),
            engine: Some(Arc::clone(&engine)),
            host_agent: None,
            worker_running: false,
            worker_generation: 0,
            stopped: true,
            init_error: None,
        }),
    });
    (rt, engine, data)
}

#[test]
fn each_control_room_is_told_what_git_needs() {
    let _g = crate::device::lock_globals();
    let mut h = Harness::configured();
    pair_alice(&mut h, 1);
    let mut config: GatewayConfig = h.engine.config().clone();
    // someone allowed who never opened a control room is told nothing
    config.allowlist.push(BOB.into());
    h.engine.set_config(config, 1);
    let transport = Arc::clone(&h.transport);
    let (rt, engine, _data) = runtime_over(h);
    let before = transport.sent().len();
    let said = || transport.sent().split_off(before);
    let line = |text: &str| ("!ctrl".to_string(), text.to_string());

    rt.on_sync_attention(SyncState::Conflicts { count: 2 });
    assert!(rt.has_queued(), "a worker is wanted for it");
    rt.sync_pass(&engine, 10);
    let first = line("2 notes have conflicts. Resolve them in Writer.");
    assert_eq!(said(), std::slice::from_ref(&first));
    rt.sync_pass(&engine, 11);
    assert_eq!(said().len(), 1, "said once");

    // that it is over is not a message, and takes back what was not said yet
    rt.on_sync_attention(SyncState::NeedsLogin);
    rt.on_sync_attention(SyncState::Clear);
    assert!(!rt.has_queued());
    rt.sync_pass(&engine, 12);
    assert_eq!(said().len(), 1);

    for state in [
        SyncState::Conflicts { count: 1 },
        SyncState::NeedsLogin,
        SyncState::HostKeyChanged,
    ] {
        rt.on_sync_attention(state);
    }
    rt.sync_pass(&engine, 13);
    assert_eq!(
        said(),
        [
            first,
            line("1 note has a conflict. Resolve it in Writer."),
            line("Git needs a new login. Set it in Writer."),
            line("The Git server's host key changed. Check it in Writer."),
        ]
    );
}
