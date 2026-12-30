//! Protocol vector and wire-compatibility integration tests in one binary.
//!
//!   cargo test -p cypher-proto --test vectors                # all of them
//!   cargo test -p cypher-proto --test vectors topics_vectors # one module

mod agent_events_vectors;
mod antigravity_decode;
mod ask_user_options_vectors;
mod chat_controls;
mod chat_delete_vectors;
mod commands_table;
mod encryption_marks_vectors;
mod goal_ask_vectors;
mod native_chat_decode;
mod notice_text_vectors;
mod notification_semantics_vectors;
mod parallel_topics_vectors;
mod permission_card_vectors;
mod plan_asks_vectors;
mod plan_text_vectors;
mod result_notices_vectors;
mod returned_steers_vectors;
mod room_owners_vectors;
mod subagent_pill_vectors;
mod topics_vectors;
mod turn_end_vectors;
mod work_v2_vectors;
