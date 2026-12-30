//! Harness integration tests in one binary (`common` holds shared fixtures).
//!
//!   cargo test -p cypher-harness --test it            # all of them
//!   cargo test -p cypher-harness --test it pi::       # one module

mod common;

mod agy;
mod agy_never_names_credentials;
mod claude;
mod mock;
mod pi;
mod pi_worker_pool;
#[cfg(unix)]
mod shell_env_resolution;
