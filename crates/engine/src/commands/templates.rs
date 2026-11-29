//! Custom commands' argument rules (docs/design/commands.md §5.2): Pi's
//! prompt templates exactly, shared with the desktop editor's preview, so they
//! live in `cypher_proto::command_templates`
//! (`protocol/vectors/command-templates-v1.json` pins them).

pub use cypher_proto::command_templates::*;
