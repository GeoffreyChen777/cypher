//! End-to-end encryption vector and completeness integration tests in one binary.
//!
//!   cargo test -p cypher-e2e --test it          # all of them
//!   cargo test -p cypher-e2e --test it vectors  # one module

mod fields_complete;
mod vectors;
