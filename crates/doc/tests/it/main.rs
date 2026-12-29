//! Session-doc and command-vector integration tests in one binary.
//!
//!   cargo test -p cypher-doc --test it                 # all of them
//!   cargo test -p cypher-doc --test it command_vectors # one module

mod agy_old_client_decode;
mod command_vectors;
mod old_client_decode;
