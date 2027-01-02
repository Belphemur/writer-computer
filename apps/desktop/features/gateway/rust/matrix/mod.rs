//! The Matrix adapter (SPECs/server-mode-spec.md §6): the only module of the app that
//! imports `matrix-sdk` and `matrix-sdk-base`. It implements the core's `GatewayTransport` seam; the pure gate and SAS
//! shaping helpers keep the SDK-specific predicates testable without network.

#[cfg(test)]
mod api_tests;
mod download;
pub mod gate;
pub mod matrix_transport;
pub mod sas;

pub use matrix_transport::MatrixTransport;
