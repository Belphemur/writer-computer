//! The one TLS crypto provider install for every reqwest client in the crate.

/// reqwest is built with `rustls-no-provider` (matching tauri-plugin-updater, which is why
/// this adds no crates to the tree), so each client makes sure a provider is installed
/// before its first TLS handshake; the first call wins and the rest are no-ops.
///
/// `ring` is deprecated since rustls 0.23.48 (no post-quantum algorithms). Moving to
/// `aws-lc-rs` pulls a C toolchain into every release build, so that stays a deliberate
/// switch of its own, not a dependency drive-by.
#[allow(deprecated)]
pub(crate) fn install_default_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}
