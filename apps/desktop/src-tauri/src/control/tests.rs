//! Identity, TLS pinning and `src/control/` boundary tests (protocol and pairing tests live
//! beside their modules).

use super::*;
use crate::control::protocol::{ControlFrame, Ping, Pong};
use crate::control::tls;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn identity_is_created_once_private_and_byte_stable() {
    let _g = crate::device::lock_globals();
    let dir = tempfile::tempdir().unwrap();
    let first = identity::load_or_create(dir.path()).unwrap();
    assert!(identity::is_host_id(&first.host_id), "{}", first.host_id);
    assert_eq!(first.host_id.len(), 32);
    assert!(first
        .host_id
        .chars()
        .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));
    assert_eq!(first.name, crate::device::name());
    assert!(!first.name.is_empty());
    assert_eq!(first.pin, tls::cert_pin(&first.cert_der));
    assert_eq!(first.pin.len(), 64);
    assert!(first
        .pin
        .chars()
        .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));
    assert!(!first.cert_pem.is_empty() && !first.key_pem.is_empty());

    let control = dir.path().join("control");
    let tls_dir = control.join("tls");
    assert_eq!(mode(&control), 0o700);
    assert_eq!(mode(&tls_dir), 0o700);
    assert_eq!(mode(&identity::identity_path(dir.path())), 0o600);
    assert_eq!(mode(&identity::key_path(dir.path())), 0o600);
    assert_eq!(mode(&identity::cert_path(dir.path())), 0o644);

    // identity.json holds exactly hostId and name, no device id
    let doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(identity::identity_path(dir.path())).unwrap())
            .unwrap();
    let obj = doc.as_object().unwrap();
    assert_eq!(obj.len(), 2, "{doc}");
    assert_eq!(obj["hostId"].as_str(), Some(first.host_id.as_str()));
    assert_eq!(obj["name"].as_str(), Some(first.name.as_str()));
    assert!(!doc
        .to_string()
        .contains(&crate::device::id(dir.path()).unwrap()));

    // second call loads the same pair, byte for byte (no rotation)
    let cert_before = std::fs::read(identity::cert_path(dir.path())).unwrap();
    let key_before = std::fs::read(identity::key_path(dir.path())).unwrap();
    let doc_before = std::fs::read(identity::identity_path(dir.path())).unwrap();
    let second = identity::load_or_create(dir.path()).unwrap();
    assert_eq!(second, first);
    assert_eq!(
        std::fs::read(identity::cert_path(dir.path())).unwrap(),
        cert_before
    );
    assert_eq!(
        std::fs::read(identity::key_path(dir.path())).unwrap(),
        key_before
    );
    assert_eq!(
        std::fs::read(identity::identity_path(dir.path())).unwrap(),
        doc_before
    );
    assert_eq!(identity::load(dir.path()).unwrap(), first);
}

#[test]
fn corrupt_or_partial_identity_is_an_error_never_rotated() {
    let _g = crate::device::lock_globals();
    let dir = tempfile::tempdir().unwrap();
    let first = identity::load_or_create(dir.path()).unwrap();
    let key_before = std::fs::read(identity::key_path(dir.path())).unwrap();

    // corrupt certificate: load fails, load_or_create fails, key untouched
    let cert_path = identity::cert_path(dir.path());
    let good_cert = std::fs::read(&cert_path).unwrap();
    std::fs::write(&cert_path, b"not a certificate").unwrap();
    assert!(identity::load(dir.path()).is_err());
    assert!(identity::load_or_create(dir.path()).is_err());
    assert_eq!(
        std::fs::read(identity::key_path(dir.path())).unwrap(),
        key_before
    );
    assert_eq!(std::fs::read(&cert_path).unwrap(), b"not a certificate");

    // corrupt key
    std::fs::write(&cert_path, &good_cert).unwrap();
    std::fs::write(identity::key_path(dir.path()), b"garbage").unwrap();
    assert!(identity::load_or_create(dir.path()).is_err());
    assert_eq!(
        std::fs::read(identity::key_path(dir.path())).unwrap(),
        b"garbage"
    );

    // partial: missing key
    let dir2 = tempfile::tempdir().unwrap();
    identity::load_or_create(dir2.path()).unwrap();
    std::fs::remove_file(identity::key_path(dir2.path())).unwrap();
    let err = identity::load_or_create(dir2.path()).unwrap_err();
    assert!(err.contains("incomplete"), "{err}");
    assert!(
        !identity::key_path(dir2.path()).exists(),
        "a partial pair is not completed silently"
    );
    // missing identity document with a pair present is incomplete too
    let dir3 = tempfile::tempdir().unwrap();
    identity::load_or_create(dir3.path()).unwrap();
    std::fs::remove_file(identity::identity_path(dir3.path())).unwrap();
    assert!(identity::load_or_create(dir3.path()).is_err());

    // missing everything: load never creates
    let empty = tempfile::tempdir().unwrap();
    assert!(identity::load(empty.path()).is_err());
    assert!(!empty.path().join("control").exists());

    // host id validation
    assert!(identity::is_host_id(&first.host_id));
    assert!(!identity::is_host_id(&"A".repeat(32)));
    assert!(!identity::is_host_id("abc"));
}

#[cfg(unix)]
#[test]
fn symlinked_control_files_are_refused_without_touching_the_target() {
    let _g = crate::device::lock_globals();
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    identity::load_or_create(dir.path()).unwrap();
    let outside = dir.path().join("outside.pem");
    std::fs::write(&outside, b"keep").unwrap();
    std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o644)).unwrap();
    let cert = identity::cert_path(dir.path());
    std::fs::remove_file(&cert).unwrap();
    symlink(&outside, &cert).unwrap();
    assert!(identity::load(dir.path()).is_err());
    assert!(identity::load_or_create(dir.path()).is_err());
    assert_eq!(std::fs::read(&outside).unwrap(), b"keep");
    assert_eq!(mode(&outside), 0o644);
}

#[test]
fn pem_decode_refuses_other_blocks_and_garbage() {
    let dir = tempfile::tempdir().unwrap();
    let id = identity::load_or_create(dir.path()).unwrap();
    let cert = tls::pem_decode(&id.cert_pem, "CERTIFICATE").unwrap();
    assert_eq!(cert, id.cert_der);
    let key = tls::pem_decode(&id.key_pem, "PRIVATE KEY").unwrap();
    assert_eq!(key, id.key_der);
    assert!(tls::pem_decode(&id.cert_pem, "PRIVATE KEY").is_err());
    assert!(tls::pem_decode("", "CERTIFICATE").is_err());
    assert!(tls::pem_decode(
        "-----BEGIN CERTIFICATE-----\n!!!\n-----END CERTIFICATE-----\n",
        "CERTIFICATE"
    )
    .is_err());
    assert!(tls::pem_decode("-----BEGIN CERTIFICATE-----\nAAAA\n", "CERTIFICATE").is_err());
}

fn test_pin_for(id: &identity::ControlIdentity) -> String {
    id.pin.clone()
}

#[test]
fn tls_handshake_succeeds_with_the_pinned_certificate_and_fails_with_another_pin() {
    let _g = crate::device::lock_globals();
    let dir = tempfile::tempdir().unwrap();
    let id = identity::load_or_create(dir.path()).unwrap();
    let server_cfg = tls::server_config(&id.cert_der, &id.key_der).unwrap();
    let client_cfg = tls::client_config(&test_pin_for(&id)).unwrap();
    let name = tls::server_name(&id.host_id).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let acceptor = tokio_rustls::TlsAcceptor::from(server_cfg.clone());
        let server = tokio::spawn(async move {
            let mut stream = acceptor
                .accept(server_io)
                .await
                .map_err(|e| e.to_string())?;
            let frame = protocol::read_frame(&mut stream, MAX_CONTROL_FRAME_BYTES)
                .await
                .map_err(|e| e.to_string())?
                .expect("client ping");
            assert_eq!(frame, ControlFrame::Ping(Ping { nonce: 7 }));
            protocol::write_frame(&mut stream, &ControlFrame::Pong(Pong { nonce: 7 }))
                .await
                .map_err(|e| e.to_string())?;
            Ok::<(), String>(())
        });
        let connector = tokio_rustls::TlsConnector::from(client_cfg);
        let mut client = connector
            .connect(name.clone(), client_io)
            .await
            .expect("pinned handshake");
        protocol::write_frame(&mut client, &ControlFrame::Ping(Ping { nonce: 7 }))
            .await
            .unwrap();
        let pong = protocol::read_frame(&mut client, MAX_CONTROL_FRAME_BYTES)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pong, ControlFrame::Pong(Pong { nonce: 7 }));
        server.await.unwrap().unwrap();

        // wrong pin: flip one hex character; the handshake must fail closed
        let mut wrong = id.pin.clone();
        let first = wrong.remove(0);
        wrong.insert(0, if first == '0' { '1' } else { '0' });
        assert_ne!(wrong, id.pin);
        let bad_cfg = tls::client_config(&wrong).unwrap();
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let acceptor = tokio_rustls::TlsAcceptor::from(server_cfg);
        let server = tokio::spawn(async move {
            let _ = acceptor.accept(server_io).await;
        });
        let connector = tokio_rustls::TlsConnector::from(bad_cfg);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            connector.connect(name, client_io),
        )
        .await
        .expect("the handshake does not hang");
        assert!(result.is_err(), "a different certificate pin is refused");
        let _ = server.await;
    });
}

#[test]
fn a_malformed_pin_is_refused_before_connecting() {
    assert!(tls::client_config("nothex").is_err());
    assert!(tls::client_config(&"a".repeat(63)).is_err());
    assert!(tls::client_config(&"g".repeat(64)).is_err());
    assert!(
        tls::client_config(&"A".repeat(64)).is_ok(),
        "case is normalised"
    );
    let dir = tempfile::tempdir().unwrap();
    let id = identity::load_or_create(dir.path()).unwrap();
    // a key that does not match the certificate fails to build a server config
    let other_dir = tempfile::tempdir().unwrap();
    let other = identity::load_or_create(other_dir.path()).unwrap();
    assert!(tls::server_config(&id.cert_der, &other.key_der).is_err());
}

/// Recursively collect the Rust sources under `dir`.
fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

fn production_files() -> Vec<std::path::PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/control");
    let mut files = Vec::new();
    rust_files(&dir, &mut files);
    files.retain(|p| p.file_name().is_some_and(|n| n != "tests.rs"));
    files.sort();
    assert!(!files.is_empty());
    files
}

#[test]
fn control_never_names_a_tauri_type_cli_or_process_command() {
    let forbidden = [
        concat!("tau", "ri::"),
        concat!("App", "Handle"),
        concat!("W", "ry"),
        concat!("crate::", "cli::"),
        concat!("std::process::", "Command"),
        "Command::new",
    ];
    for path in production_files() {
        let source = std::fs::read_to_string(&path).unwrap();
        for word in forbidden {
            assert!(!source.contains(word), "{}: names {word}", path.display());
        }
    }
}

#[test]
fn control_never_names_a_feature_id_literally() {
    for path in production_files() {
        let source = std::fs::read_to_string(&path).unwrap();
        let found = crate::features::core_names_no_feature_tests::literal_feature_calls(&source);
        assert!(
            found.is_empty(),
            "{} names a feature id: {found:?}",
            path.display()
        );
    }
}
