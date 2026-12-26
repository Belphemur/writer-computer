//! Host logging: `logging::init_host` writes `<data-dir>/logs/writer.<date>.log` (never the OS
//! log dir / `$HOME`) and the tail reads it back through the one pipeline.

#[test]
fn init_host_writes_under_the_data_dir_and_nothing_under_home() {
    let data = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("XDG_DATA_HOME", home.path().join(".local/share"));

    let dir = desktop_lib::logging::init_host(data.path(), "writer", false)
        .expect("the host log directory");
    assert_eq!(dir, desktop_lib::logging::host_log_dir(data.path()));
    tracing::warn!(target: "serve", "host logging probe line");
    log::warn!(target: "serve", "host logging probe line two");
    desktop_lib::logging::shutdown();

    let under_home: Vec<_> = std::fs::read_dir(home.path()).unwrap().collect();
    assert!(
        under_home.is_empty(),
        "init_host must write nothing under HOME: {under_home:?}"
    );
    let files: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        files
            .iter()
            .any(|n| n.starts_with("writer.") && n.ends_with(".log")),
        "{files:?}"
    );
    let lines = desktop_lib::logging::tail::tail(&dir, "serve", 10);
    assert!(
        lines
            .iter()
            .any(|l| l.message.contains("host logging probe line")),
        "{lines:?}"
    );
}
