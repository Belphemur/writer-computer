//! The one TLS crypto provider install for every reqwest client in the crate.

/// reqwest is built with `rustls-no-provider` (matching tauri-plugin-updater, which is why
/// this adds no crates to the tree), so each client makes sure a provider is installed
/// before its first TLS handshake; the first call wins and the rest are no-ops.
///
/// rustls 0.23.48 deprecated the *ring* provider — it cannot do post-quantum key exchange.
/// The replacement the rustls team ships is aws-lc-rs, a drop-in ring replacement, which
/// prefers `X25519MLKEM768` by default even with `default-features = false`. It compiles
/// AWS-LC's C sources, so the build needs cmake (`scripts/linux-build-deps.txt`).
pub(crate) fn install_default_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}
