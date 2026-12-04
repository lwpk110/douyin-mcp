/// Install the process-wide Rustls `ring` CryptoProvider once.
///
/// Reuses `ring` instead of `aws-lc-rs` so pure-Rust TLS works on hosts without
/// CMake/NASM while remaining zero-OpenSSL and static-build friendly.
/// Install the process-wide Rustls `ring` CryptoProvider once.
///
/// Reuses `ring` instead of `aws-lc-rs` so pure-Rust TLS works on hosts without
/// CMake/NASM while remaining zero-OpenSSL and static-build friendly.
#[allow(deprecated)]
pub fn ensure_rustls_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}
