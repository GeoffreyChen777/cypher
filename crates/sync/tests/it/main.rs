//! Sync integration tests in one binary (`common` holds shared fixtures).
//!
//! `registry_client` and `registry_transport` drive the in-process registry
//! server behind the `mock-server` feature; gating them here keeps
//! `--all-targets` builds working without `--features mock-server`.
//!
//!   cargo test -p cypher-sync --features mock-server --test it

mod common;

#[cfg(feature = "mock-server")]
mod registry_client;
mod registry_edge;
#[cfg(feature = "mock-server")]
mod registry_transport;
mod shipped_decoders;
