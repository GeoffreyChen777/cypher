# Cross-language mirrors

Some wire codecs and pure logic exist in more than one language: the Rust
engine and clients, the TypeScript Edge Worker and the Swift iPhone client. This
page lists every deliberate mirror, the file that implements it in each
language, the test that pins it, and the shared vectors in
[`vectors/`](vectors/) where they exist.

**Rule: a change to a mirrored contract changes every implementation and its
vectors in one commit.** Each implementation's header cites this page.

## Mirrors with shared vectors

Every language loads the same JSON file and runs every case in it.

| Mirror | Rust | TypeScript | Swift | Vectors |
| --- | --- | --- | --- | --- |
| Registry merge core and HLC (`encodeHlc`, `hlcNewer`, `applyOp`, `maxClock`, `rowToSeedOp`) | [`crates/doc/src/registry/core.rs`](../crates/doc/src/registry/core.rs); tests [`registry/tests.rs`](../crates/doc/src/registry/tests.rs) (`shared_vectors_*`) | [`apps/edge/src/registry/registry-core.ts`](../apps/edge/src/registry/registry-core.ts); [`registry-core.test.ts`](../apps/edge/src/registry/registry-core.test.ts) | [`Sync/RegistryCore.swift`](../apps/ios/Cypher/Sync/RegistryCore.swift); [`RegistryCoreTests.swift`](../apps/ios/CypherTests/Sync/RegistryCoreTests.swift) | [`registry-core-v1.json`](vectors/registry-core-v1.json) |
| chat2 frame codec `[type u8][headerLen u32 LE][header JSON][payload]` (incl. Wave 3 `stream` `0x0c`, `peers` `0x0d`, `hello.caps: ["ephemeral"]`) | [`crates/sync/src/chat_frames.rs`](../crates/sync/src/chat_frames.rs) (inline tests) | [`apps/edge/src/chat/chat-frames.ts`](../apps/edge/src/chat/chat-frames.ts); [`chat-frames.test.ts`](../apps/edge/src/chat/chat-frames.test.ts) | [`Sync/ChatFrames.swift`](../apps/ios/Cypher/Sync/ChatFrames.swift); [`ChatFramesTests.swift`](../apps/ios/CypherTests/Sync/ChatFramesTests.swift) | [`chat-frames-v1.json`](vectors/chat-frames-v1.json) |
| Device-room frame codec `uleb128(len) ‖ header JSON ‖ payload`, header key order `s, k, to, from` | [`crates/rpc/src/device_room/frames.rs`](../crates/rpc/src/device_room/frames.rs); tests [`device_room/tests.rs`](../crates/rpc/src/device_room/tests.rs) | [`apps/edge/src/device/device-frame.ts`](../apps/edge/src/device/device-frame.ts); [`device-frame.test.ts`](../apps/edge/src/device/device-frame.test.ts) | [`Sync/DeviceRelayClient.swift`](../apps/ios/Cypher/Sync/DeviceRelayClient.swift) (frame codec); [`DeviceFrameTests.swift`](../apps/ios/CypherTests/Sync/DeviceFrameTests.swift) | [`device-frames-v1.json`](vectors/device-frames-v1.json) |
| Bot network frames (`ask`, `answer`, `state`, `link`) and invite codes | [`crates/proto/src/bot_wire.rs`](../crates/proto/src/bot_wire.rs) (inline tests) | [`apps/edge/src/bots/bot-frames.ts`](../apps/edge/src/bots/bot-frames.ts); [`bot-frames.test.ts`](../apps/edge/src/bots/bot-frames.test.ts) | — | [`bot-frames-v1.json`](vectors/bot-frames-v1.json) |
| Stream preview codec (inactive: the Edge relay is removed) | [`crates/sync/src/stream_preview.rs`](../crates/sync/src/stream_preview.rs) (inline tests) | — (the Edge rejects preview frames: `apps/edge/test/workerd/preview.workerd.test.ts`) | [`Sync/StreamPreview.swift`](../apps/ios/Cypher/Sync/StreamPreview.swift); [`StreamPreviewTests.swift`](../apps/ios/CypherTests/Sync/StreamPreviewTests.swift) | [`stream-preview-v1.json`](vectors/stream-preview-v1.json) |
| Device trust: chain entries (`signingBytes`, hash, replay rules, refusal reasons), pairing code and MACs, Noise IK transcript and fragmenting | [`crates/trust/src`](../crates/trust/src); generator and check [`crates/trust/tests/vectors.rs`](../crates/trust/tests/vectors.rs) | [`apps/edge/src/trust/trust-chain.ts`](../apps/edge/src/trust/trust-chain.ts) (chain only); [`trust-chain.test.ts`](../apps/edge/src/trust/trust-chain.test.ts), [`trust-room.workerd.test.ts`](../apps/edge/test/workerd/trust-room.workerd.test.ts) | [`Sync/DeviceTrust.swift`](../apps/ios/Cypher/Sync/DeviceTrust.swift); [`scripts/tests/device-trust-vectors.swift`](../scripts/tests/device-trust-vectors.swift) | [`device-trust-v1.json`](vectors/device-trust-v1.json) |
| End-to-end keys: AK records and the ring, HPKE envelopes to chain keys (opened, refused), the recovery passphrase (normalisation, RFC 9106 Argon2id, seed → X25519) and record, the policy record and the readiness rule (docs/design/e2e-chats.md §3, §8.2) | [`crates/e2e/src`](../crates/e2e/src) (`keys.rs`, `recovery.rs`, `policy.rs`); generator and check [`crates/e2e/tests/it/vectors.rs`](../crates/e2e/tests/it/vectors.rs) | [`apps/edge/src/e2e/e2e-records.ts`](../apps/edge/src/e2e/e2e-records.ts) (record shapes, signing bytes, signatures against the chain); [`e2e-records.test.ts`](../apps/edge/src/e2e/e2e-records.test.ts) | [`Sync/E2EKeys.swift`](../apps/ios/Cypher/Sync/E2EKeys.swift), [`Sync/E2ERecovery.swift`](../apps/ios/Cypher/Sync/E2ERecovery.swift) (vendored Argon2 C), [`Sync/E2EPolicy.swift`](../apps/ios/Cypher/Sync/E2EPolicy.swift); [`E2ETests.swift`](../apps/ios/CypherTests/Sync/E2ETests.swift), [`scripts/tests/e2e-vectors.swift`](../scripts/tests/e2e-vectors.swift) | [`e2e-keys-v1.json`](vectors/e2e-keys-v1.json) |
| End-to-end envelopes: the 28-byte header and its refusals, AAD bindings, rows (incl. Wave 3 `FRAME.stream` fixed `batch_id = "stream"`)/checkpoints/frontiers/sealed fields, key wraps, the checkpoint–frontier pairing, the sealed-fields table and its §6.2 read rule (docs/design/e2e-chats.md §4, §6; docs/design/do-cost-wave3-migration.md) | [`crates/e2e/src`](../crates/e2e/src) (`envelope.rs`, `wrap.rs`, `fields.rs`); [`crates/e2e/tests/it/vectors.rs`](../crates/e2e/tests/it/vectors.rs), [`fields_complete.rs`](../crates/e2e/tests/it/fields_complete.rs) | [`apps/edge/src/e2e/e2e-records.ts`](../apps/edge/src/e2e/e2e-records.ts) (`checkHeader` only, no cryptography) | [`Sync/E2EEnvelope.swift`](../apps/ios/Cypher/Sync/E2EEnvelope.swift), [`Sync/E2EKeys.swift`](../apps/ios/Cypher/Sync/E2EKeys.swift) (wraps), [`Sync/E2EFields.swift`](../apps/ios/Cypher/Sync/E2EFields.swift); [`E2ETests.swift`](../apps/ios/CypherTests/Sync/E2ETests.swift), [`scripts/tests/e2e-vectors.swift`](../scripts/tests/e2e-vectors.swift) | [`e2e-rows-v1.json`](vectors/e2e-rows-v1.json) |
| Signed durable commands and launch records: the bytes a signature covers, from the entry's Loro value tree | [`crates/doc/src/command_auth.rs`](../crates/doc/src/command_auth.rs); generator and check [`crates/doc/tests/it/command_vectors.rs`](../crates/doc/tests/it/command_vectors.rs) | — (the Edge never sees inside commands) | [`Sync/CommandSignature.swift`](../apps/ios/Cypher/Sync/CommandSignature.swift); [`scripts/tests/command-signing-vectors.swift`](../scripts/tests/command-signing-vectors.swift), [`DeviceTrustTests.swift`](../apps/ios/CypherTests/Sync/DeviceTrustTests.swift) | [`command-signing-v1.json`](vectors/command-signing-v1.json) |
| Git refs in chat text (`#123`, `owner/repo#123`, GitHub pull/issue/commit URLs, commit SHAs) for the hover cards | [`crates/proto/src/git_refs.rs`](../crates/proto/src/git_refs.rs) (`find_git_refs`; inline tests) | — | [`Markdown/GitRefs.swift`](../apps/ios/Cypher/Markdown/GitRefs.swift); [`GitRefsTests.swift`](../apps/ios/CypherTests/Transcript/GitRefsTests.swift) | [`git-refs-v1.json`](vectors/git-refs-v1.json) |
| Chat file previews: which paths preview (csv, tsv, pdf, video, html, svg), size caps, the csv/tsv head as a table, path-only paragraphs | [`crates/ui/src/markdown/file_preview.rs`](../crates/ui/src/markdown/file_preview.rs) (inline tests, `shared_*`) | — | — (port pending) | [`file-previews-v1.json`](vectors/file-previews-v1.json) |
| Preview reducer | [`crates/sync/src/preview_link.rs`](../crates/sync/src/preview_link.rs) (inline tests) | — | [`Sync/PreviewProjection.swift`](../apps/ios/Cypher/Sync/PreviewProjection.swift); [`PreviewProjectionTests.swift`](../apps/ios/CypherTests/Sync/PreviewProjectionTests.swift) | [`preview-reducer-v1.json`](vectors/preview-reducer-v1.json) |
| Plan text reader (`PlanText::of`: a row's `bodyRev`/`resultRev` against the workspace chat doc's `planBodies` entry, docs/design/plan-body.md) | [`crates/proto/src/plan_body.rs`](../crates/proto/src/plan_body.rs); [`crates/proto/tests/vectors/plan_text_vectors.rs`](../crates/proto/tests/vectors/plan_text_vectors.rs) | — | [`Bots/PlanText.swift`](../apps/ios/Cypher/Bots/PlanText.swift); [`PlanTextTests.swift`](../apps/ios/CypherTests/Bots/PlanTextTests.swift) | [`plan-text-v1.json`](vectors/plan-text-v1.json) |
| Slash command test (`slash_command`: whether a sent message ran as a slash command, from the host's `ListCommands` names or, before they load, the strict `/name` shape rule) | [`crates/ui/src/slash_command.rs`](../crates/ui/src/slash_command.rs) (inline tests) | — | [`Composer/SlashCommandText.swift`](../apps/ios/Cypher/Composer/SlashCommandText.swift); [`SlashCommandTextTests.swift`](../apps/ios/CypherTests/Composer/SlashCommandTextTests.swift) | [`slash-commands-v1.json`](vectors/slash-commands-v1.json) |
| Goal strip: what a client shows for a chat's goal (`WatchChatGoal` frame; the phone reads `meta.goal`) and its buttons (docs/design/commands.md §3.8) | [`crates/ui/src/composer/goal.rs`](../crates/ui/src/composer/goal.rs) (`goal_strip_vectors`) | — | [`Composer/GoalStrip.swift`](../apps/ios/Cypher/Composer/GoalStrip.swift); [`GoalStripTests.swift`](../apps/ios/CypherTests/Composer/GoalStripTests.swift) | [`goal-strip-v1.json`](vectors/goal-strip-v1.json) |
| Command table: the engine's `/` commands for every runtime, its `ListCommands` replies (legacy and `table: 1`) and each platform's `/` menu rule (docs/design/commands.md §2) | [`crates/engine/src/commands/table.rs`](../crates/engine/src/commands/table.rs); [`crates/engine/tests/it/turns/commands_table.rs`](../crates/engine/tests/it/turns/commands_table.rs); [`crates/proto/tests/vectors/commands_table.rs`](../crates/proto/tests/vectors/commands_table.rs) (the shipped decoder); [`crates/ui/src/composer/slash_menu.rs`](../crates/ui/src/composer/slash_menu.rs) (`commands_table_render_vectors`) | — | [`Composer/SlashCommands.swift`](../apps/ios/Cypher/Composer/SlashCommands.swift) (`SlashMenu.sections`); [`CommandsTableTests.swift`](../apps/ios/CypherTests/Composer/CommandsTableTests.swift) | [`commands-v1.json`](vectors/commands-v1.json) |
| Custom commands' argument rules: Pi's prompt templates (`parseCommandArgs`, `substituteArgs`) for the owner's `/name args` (docs/design/commands.md §5.2) | [`crates/proto/src/command_templates.rs`](../crates/proto/src/command_templates.rs) (inline tests; the engine and the desktop editor's preview use it) | [`pi-runtime/tools/command-templates.staged.test.mjs`](../pi-runtime/tools/command-templates.staged.test.mjs) (the staged Pi's own functions) | — | [`command-templates-v1.json`](vectors/command-templates-v1.json) |
| Tool kinds: what a runtime's tool call becomes in the transcript, `(runtime, name, input) → ToolCall` (docs/design/runtimes.md §4; Pi and Claude names) | [`crates/harness/src/pi/wire.rs`](../crates/harness/src/pi/wire.rs) (`pi_typed_call`); [`pi/tests.rs`](../crates/harness/src/pi/tests.rs) (`tool_kinds_vectors`); each Claude row's `piTwin` and its chip: [`crates/ui/src/transcript/tests.rs`](../crates/ui/src/transcript/tests.rs) (`tool_kinds_chip_vectors`) | — | [`Transcript/ToolChipContent.swift`](../apps/ios/Cypher/Transcript/ToolChipContent.swift); [`ToolKindsChipTests.swift`](../apps/ios/CypherTests/Transcript/ToolKindsChipTests.swift) | [`tool-kinds-v1.json`](vectors/tool-kinds-v1.json) |
| Claude-runtime chat models: a `claude-code` chat's picker rows, group, model name and effort chip, from the Pi catalog's Claude-subscription rows (docs/design/runtimes.md §15.6) | [`crates/ui/src/pickers/pure.rs`](../crates/ui/src/pickers/pure.rs) (`native_claude_models`); [`pickers/tests.rs`](../crates/ui/src/pickers/tests.rs) (`native_claude_model_vectors`) | — | [`Models/HarnessCatalog.swift`](../apps/ios/Cypher/Models/HarnessCatalog.swift) (`chatModels`); [`NativeClaudeModelsTests.swift`](../apps/ios/CypherTests/Composer/NativeClaudeModelsTests.swift) | [`native-claude-models-v1.json`](vectors/native-claude-models-v1.json) |
| Workspace chat topics: `botSegments`/`botDecisions` rows, the closed-topic marker and topic post, the timeline, decision order, search-hit targets, the migration cut, quote matching and the card and divider wording (docs/design/workspace-segments.md §12) | [`crates/proto/src/bot_topics.rs`](../crates/proto/src/bot_topics.rs); [`crates/proto/tests/vectors/topics_vectors.rs`](../crates/proto/tests/vectors/topics_vectors.rs) (also the 0.4.10 decoders); the desktop's `topics_vectors` test (step 3, `crates/ui/src/shell/bots/topics.rs`) | — | `Bots/BotTopics.swift`; `TopicsVectorTests.swift` (step 3) | [`workspace-topics-v1.json`](vectors/workspace-topics-v1.json) |
| Work v2: `BotWork` `WorkKind` (`orchestrate`/`delegate`), `contextEntryId`, `worktree`, live steer target resolution (`steer_target_chat_id`), Topic spine projection, single-task-aware display labels, and Topic-grouped Work history / All Work (`docs/design/work-v2.md`) | [`crates/proto/src/bot_records.rs`](../crates/proto/src/bot_records.rs), [`crates/proto/src/parallel_topics.rs`](../crates/proto/src/parallel_topics.rs); [`crates/proto/tests/vectors/work_v2_vectors.rs`](../crates/proto/tests/vectors/work_v2_vectors.rs) | — | [`WorkV2Tests`](../apps/ios/CypherTests/Bots/WorkV2Tests.swift) | [`work-v2-v1.json`](vectors/work-v2-v1.json) |
| Permission card: the structured payload beside a permission question (`PermissionPrompt.card`), its wording per language and each client's rendered sections; rows from real audit lines (docs/design/permission-card.md §9) | [`crates/ui/src/composer/permission_card.rs`](../crates/ui/src/composer/permission_card.rs) (`card_view`; tests `the_card_view_draws_every_vector_row_in_both_languages`, `the_fallback_row_reads_through_todays_parse`); [`crates/proto/tests/vectors/permission_card_vectors.rs`](../crates/proto/tests/vectors/permission_card_vectors.rs) | [`pi-runtime/tools/permission-card-vectors.test.mjs`](../pi-runtime/tools/permission-card-vectors.test.mjs) (shape, render rule, the mark line; step 2 adds the producer, `pi-runtime/policy/card.ts`) | — (step 3: [`Composer/PermissionPanel.swift`](../apps/ios/Cypher/Composer/PermissionPanel.swift)) | [`permission-card-v1.json`](vectors/permission-card-v1.json) |
| Encryption marks: which mark a chat carries where chats are listed (only where its encryption differs from the account's default) and when its page shows the no-key notice (docs/design/e2e-chats.md §11, §15 Q15) | [`crates/proto/src/encryption.rs`](../crates/proto/src/encryption.rs) (`EncryptionBadge`, `chat_locked_here`); [`crates/proto/tests/vectors/encryption_marks_vectors.rs`](../crates/proto/tests/vectors/encryption_marks_vectors.rs); the desktop's glyphs: [`crates/ui/src/encryption/tests.rs`](../crates/ui/src/encryption/tests.rs) (`chat_marks_follow_the_shared_vectors`) | — | [`Session/EncryptionBadge.swift`](../apps/ios/Cypher/Session/EncryptionBadge.swift) (`EncryptionBadge.forChat`, `lockedHere`); [`EncryptionBadgeTests.swift`](../apps/ios/CypherTests/Session/EncryptionBadgeTests.swift) | [`encryption-marks-v1.json`](vectors/encryption-marks-v1.json) |
| Room owners: which registry row kinds own sync rooms in the Edge's ChatRoom namespace and the doc ids a row owns (`chats` → the chat id; `memoryStores` → the store id and its `-archive`), so the orphan sweep knows every room is someone's (docs/design/cloud-delete.md §5.1) | [`crates/proto/src/rooms.rs`](../crates/proto/src/rooms.rs) (`ROOM_OWNERS`; `MemoryScope::archive_id` uses its rule); [`crates/proto/tests/vectors/room_owners_vectors.rs`](../crates/proto/tests/vectors/room_owners_vectors.rs) (also: every declared `KIND_…` is classified) | [`apps/edge/src/registry/room-owners.ts`](../apps/edge/src/registry/room-owners.ts) (`GET /internal/chats`, the sweep); [`room-owners.test.ts`](../apps/edge/src/registry/room-owners.test.ts) | — (iOS opens no room the engine doesn't) | [`room-owners-v1.json`](vectors/room-owners-v1.json) |
| Chat delete: which chats a chat's delete tombstones (the chat and every chat below it through `child.parentChatId`, at any depth; docs/design/cloud-delete.md §2) | [`crates/proto/src/chat_tree.rs`](../crates/proto/src/chat_tree.rs) (`chat_and_descendants`, used by `RegistryDoc::delete_chat_tree`); [`crates/proto/tests/vectors/chat_delete_vectors.rs`](../crates/proto/tests/vectors/chat_delete_vectors.rs) | — | [`Sync/WorkspaceStore.swift`](../apps/ios/Cypher/Sync/WorkspaceStore.swift) (`chatAndDescendants`, `deleteChat`); [`ChatDeleteVectorTests.swift`](../apps/ios/CypherTests/Sync/ChatDeleteVectorTests.swift) | [`chat-delete-v1.json`](vectors/chat-delete-v1.json) |
| Sealed writes without a key: what a write to an encrypted row sends, holds for the key, or leaves out when the device has no write key (docs/design/e2e-chats.md §6.1) | [`crates/doc/src/registry/sealing.rs`](../crates/doc/src/registry/sealing.rs) (`seal_set`); [`registry/tests.rs`](../crates/doc/src/registry/tests.rs) (`shared_vectors_sealed_writes_without_a_key`) | — | [`Sync/E2EFields.swift`](../apps/ios/Cypher/Sync/E2EFields.swift) (`keylessWrite`), [`Sync/RegistryCore.swift`](../apps/ios/Cypher/Sync/RegistryCore.swift) (`sealedForWrite`, `held`, `writeHeld`); [`SealedWritesVectorTests.swift`](../apps/ios/CypherTests/Sync/SealedWritesVectorTests.swift) | [`sealed-writes-v1.json`](vectors/sealed-writes-v1.json) |
| Policy calls: the Pi ↔ Claude Code tool pairs (D3) and every audit-replay case's outcome, reason class and owner question (docs/design/runtimes.md §5.3) | — | [`pi-runtime/tools/policy-calls.staged.test.mjs`](../pi-runtime/tools/policy-calls.staged.test.mjs) (Pi adapter; the fake-SDK half is skipped until phase 2) | — | [`policy-calls-v1.json`](vectors/policy-calls-v1.json) |
| Permission control's master switch: on unless the device's `permissions.json` says `"enabled": false` (docs/design/permission-control.md, Master switch) | [`crates/engine/src/pi/permissions.rs`](../crates/engine/src/pi/permissions.rs) (`control_enabled`; test `the_master_switch_follows_the_shared_vectors`) | [`pi-runtime/policy/config.ts`](../pi-runtime/policy/config.ts) (`permissionControlEnabled`); [`cypher-permissions.test.mjs`](../pi-runtime/extensions/cypher-permissions.test.mjs) | — (reads the engine's `enabled`; [`Models/PermissionSettings.swift`](../apps/ios/Cypher/Models/PermissionSettings.swift) reads a missing one as on) | [`permission-control-v1.json`](vectors/permission-control-v1.json) |
| Unified notification semantics (Phase 1): `(SessionAsk, context) → (eventKind, sourceKind)`, `projectName` sanitization, APNs `{title, body}` formatting, and settings/routine gating (docs/design/notifications.md) | [`crates/proto/src/notifications.rs`](../crates/proto/src/notifications.rs); [`crates/proto/tests/vectors/notification_semantics_vectors.rs`](../crates/proto/tests/vectors/notification_semantics_vectors.rs) | Step 2 (`apps/edge/src/notifications/`) | Step 4 (`apps/ios/Cypher/Notifications/`) | [`notification-semantics-v1.json`](vectors/notification-semantics-v1.json) |

CI checks both languages for changes to the mirrored preview, trust, command,
E2E and Work v2 contracts. Shared vector changes run both regular suites.
For Swift-only mirror changes, `bash scripts/check.sh rust-vectors` runs the
Rust counterpart. For Rust-only mirror changes, `bash scripts/check.sh macos-vectors`
runs the five standalone Swift runners without a simulator. Changes to the
standalone runners and manual CI runs also exercise them.

## Mirrors pinned by per-language tests

No shared file; each language's tests pin the behaviour, so a change updates
the tests on every side by hand.

| Mirror | Rust | TypeScript | Swift |
| --- | --- | --- | --- |
| Registry JSON wire frames (`hello` with `caps` incl. `conn_presence`, `paged_sync`, `push`, `presence`, `notify`, `probe` ↔ `state`, `state_paged`, `rows`, `ack`, `presence`, `presence_gone`, `presence_mode`, `notified`, `trust`, `probe-ok`, `error`) and `GET /rows?paged=1` pagination | `crates/sync/src/registry/frames.rs`, `crates/sync/src/registry/actor.rs`; `crates/sync/tests/it/registry_client.rs`, `registry_transport.rs` (`mock-server` feature), `registry_edge.rs` (against a running Edge) | `apps/edge/src/registry/registry-room.ts`; the `RegistryRoom` workerd tests in `apps/edge/test/workerd/` (incl. `conn-presence.workerd.test.ts`, `registry-paged-sync.workerd.test.ts`) | `Sync/RegistryClient.swift`, `App/AppConfig.swift`; `RegistryClientLifecycleTests.swift` |
| chat2 catch-up plan | `crates/sync/src/chat_client.rs` (`plan_catch_up`); `chat_client/tests.rs` | — (the server only reports state) | `Sync/ChatFrames.swift` (`chatPlanCatchUp`); `ChatFramesTests.testPlanCatchUp` |
| Room liveness constants (ping 15 s, silence lease 45 s, hello 15 s, probe 10 s, probe after 15 min quiet, backoff 250 ms to 30 s; `conn_presence` 120 s idle beat / 180 s TTL vs 15 s / 45 s legacy fallback) | `crates/sync/src/chat_client.rs`, `crates/sync/src/registry.rs`, `crates/engine/src/host/workspace_host/presence.rs` | — | `Sync/RoomSocketLifecycle.swift`, `Sync/RegistryClient.swift`, `Sync/WorkspaceStore.swift` |
| Bot network limits (question 8 KiB, answer 64 KiB, 30/h, 200/day, 3 in flight, 7-day expiry), route bodies and error codes | `crates/proto/src/bot_wire.rs`; `crates/engine/tests/it/bots/network.rs` (fake Edge) | `apps/edge/src/bots/bot-frames.ts`, `bot-room.ts`; `test/workerd/bot-room.workerd.test.ts` | — |
| Device-room nudge kinds `nudge` `{chatId}` and `bots` `{botRoomId}` | `crates/rpc/src/device_room.rs` (`NUDGE_KIND`, `BOTS_NUDGE_KIND`); `tests/device_room.rs` | `apps/edge/src/device/device-room.ts` | — |
| Device-room relay kind `" relay"`, relay error codes, host liveness | `crates/rpc/src/device_room.rs` (`RELAY_KIND`, `HOST_OFFLINE`, …) | `apps/edge/src/device/device-room.ts` (`RELAY_KIND`, `HOST_LIVENESS_MS`); `device-room.test.ts` | `Sync/DeviceRelayClient.swift` |
| Transcript delta frames (`WatchDocMessages`) | `crates/doc/src/transcript_delta.rs` | — | `Sync/TranscriptFeed.swift`; `SideChatTests.swift` |
| Agent prompt envelope (comments, session references, translation markers) | `crates/proto/src/agent_prompt.rs` | `pi-runtime/extensions/cypher-translation.ts`; `cypher-translation.test.mjs` | `Models/Comments.swift`, `Composer/SessionReferences.swift`; `CommentsTests.swift`, `MentionsTests.swift` |
| Translation language aliases | `crates/engine/src/pi/translation.rs` | `pi-runtime/extensions/cypher-translation.ts` (`LANGUAGE_ALIASES`) | — |
| Notifications model (badge payload, preferences) | — | `apps/edge/src/notifications/notifications-model.ts`; `notifications-model.test.ts` | `Notifications/NotificationModels.swift`; `NotificationTests.swift` |
| Subagent aggregation | `crates/ui/src/subagents.rs` | — | `Models/Subagents.swift`; `SubagentsTests.swift` |
| Artifact fences (a bare `artifact` info word, kind, `title=`) | `crates/ui/src/markdown/parser.rs` (`artifact_info`); `markdown/parser/tests.rs` | `crates/harness/src/pi/chat-rendering.ts` (the guide that names the fence) | `Markdown/ArtifactFence.swift`; `ArtifactTests.swift` |
| Artifact patch fences (`artifact-patch`, `title=`, SEARCH/REPLACE hunks folded over the page's latest version) | `crates/ui/src/markdown/artifact/patch.rs`, `crates/ui/src/transcript/artifacts.rs`; vectors `artifact-patch-v1.json` | `crates/harness/src/pi/explain.ts` (the explainer's guide); `explain.test.mjs` | `Markdown/ArtifactPatch.swift`, `Sync/ArtifactOutline.swift`; `ArtifactPatchTests.swift`, `ArtifactOutlineTests.swift` |

The iPhone app also ports desktop UI logic (markdown parser, theme, transcript
rows, slash menu, context ring, loaders); those files cite their desktop source
in their first line and are not wire contracts.

## Vector files

JSON, 2-space indent; byte strings are lowercase hex. A new version of a
contract gets a new file (`-v2`) rather than an edit that breaks older readers.

### `registry-core-v1.json`

An object with one array per function. Rows and ops are in their wire shape
(`{kind, id, seq, deleted, delHlc?, fields, clocks}` and
`{kind, id, op, set?, hlc, clocks?}`).

- `finalTombstones`: the row kinds whose tombstone is final (`chats`,
  `sessions`): a delete of such a row wins whatever its clocks, and no op
  revives it. Each implementation's list must equal it.
- `encodeHlc`: `{name, ms, counter, device, hlc}` — `encodeHlc(ms, counter, device) == hlc`.
- `hlcNewer`: `{name, a, b, newer}` — `hlcNewer(a, b) == newer`; `b: null` is
  a field never written.
- `applyOp`: `{name, row, steps}` — start from `row` (`null` = no row) and apply
  each step's `op` in turn. A step with `changed: true` must produce exactly its
  `row`; one with `changed: false` must return the input row unchanged (or no
  row). Each step's result is the next step's input.
- `maxClock`: `{name, row, hlc}` — `hlc: null` when the row has no clock.
- `rowToSeedOp`: `{name, row, op}` — `rowToSeedOp(row) == op`, and applying
  `op` to no row recreates `row` exactly.
- `convergence`: `{name, prefix, permute, row}` — apply `prefix`, then the
  `permute` ops in every order; every order must end at `row`.

### `chat-frames-v1.json`

- `types`: frame name → type byte (`0x01`–`0x0d`, including Wave 3 `stream = 0x0c` and
  `peers = 0x0d` negotiated via `hello.caps: ["ephemeral"]`); `maxHeaderBytes`: the
  header size limit.
- `encode`: `{name, type, header, payload, hex}` — encoding gives `hex`, and
  decoding `hex` gives back `type`, `header` and `payload`. Header keys are
  sorted, because the Swift encoder sorts them.
- `malformed`: `{name, hex}` — every decoder rejects these.
- `unknownType`: frames with a type byte nobody defines. The clients (Rust,
  Swift) decode them so they can skip future frame types; the Edge rejects them.
- `headerSize`: `{name, bytes, valid}` — a `hello` frame whose header
  `{"pad":"xx…"}` is `bytes` long decodes iff `valid`.

### `device-frames-v1.json`

- `frames`: `{name, header, json, payload, hex}` — `json` is the header's
  exact serialization (key order `s, k, to, from`, absent keys omitted);
  encoding gives `hex` and decoding gives back `header` and `payload`. The Swift
  client encodes from `json` because it builds header strings directly.
- `malformed`: `{name, hex}` — every decoder rejects these, including a sixth
  length byte (overflow, never a wrapped small length) and lengths past the
  buffer. Header shape is not shared: the Edge relays any JSON header, the Rust
  codec requires `s` and `k`.

### `bot-frames-v1.json`

- `frames`: `{name, frame}` — every decoder accepts `frame` and gives it back
  unchanged (Rust re-serializes it to the same JSON; absent optional keys stay
  absent). Exchange states are snake_case (`awaiting_review`).
- `invalid`: `{name, frame}` — every decoder rejects these. A frame whose `t` no
  side knows is not invalid: the Rust client decodes it as `Unknown` and skips it.
- `codes`: `{code, room, secret}` — splitting an invite code `<botRoomId>.<secret>`
  (trimmed) gives `room` and `secret`, or `null` for both when it is not a code.

### `stream-preview-v1.json`, `preview-reducer-v1.json`

Arrays. Stream preview cases are `{name, kind, header, text}` to encode or
`{name, hex}` to decode, with `valid`; reducer cases are frames
`{kind, header, text}` applied in order with the expected `display`,
`interrupted` and `replies`. The preview protocol is dormant: the Rust and Swift clients
carry it, but no Edge relays it (the production `ChatRoom` rejects its frames).

### `plan-text-v1.json`

An object; `planText` holds `{name, work, bodies, expect}`: `work` is a
`botWork` row, `bodies` the `planBodies[workId]` entry as the chat doc holds
it (`null`: no entry; each of its `plan` and `result` parts is read on its own,
and one that doesn't read is missing). `PlanText.of(work, bodies)` gives
`expect`'s `instruction`, `details` (in step order), `plan`, `result` and
`resultSource` (`row`, `body` or `preview`) and `loading`.

### `slash-commands-v1.json`

An object; `cases` holds `{name, text, commands, expect}`: `commands` is the
host's command names for the chat's harness (`null`: not loaded; an empty list
counts as none) and `expect` the leading `/command` token when `text` runs as
a slash command, else `null`. The file's `description` states the rule.

### `commands-v1.json`

An object: `table` is the engine's command table (one row per command, each
runtime's `class` with its `run` or `unavailable` reason), `piListed` a Pi
host's own list, `listings` the `ListCommands` replies (`expectNames` for a
legacy reply, `reply` for `table: 1`), and `render` the `/` menu cases
`{name, platform, listing, query, shown, expect}`, `expect` being the groups
with their rows `{label, enabled, detail}`. A listing may carry `spaces` and
`customs` (custom commands as `SaveCustomCommand` takes them, saved before the
call) and a render case a `spaceId` (the chat's project). The file's `about`
states the rules.

### `room-owners-v1.json`

An object: `roomPrefixes` (the ChatRoom name prefixes every doc id has a room under), `kinds` `{kind, lifecycle, docs}` (the table; a doc rule `{maxChars?, suffix?}` names a doc id from the row id, counting characters as Unicode scalar values; lifecycle `chat` or `kept`), `notRoomOwning` (every other registry row kind the engine declares), `docIds` `{name, kind, id, docIds}` and `memoryScopes` `{scope, userKey, storeId, archiveId}` (a memory store's ids as the engine names them). The file's `about` states the rules.

### `chat-delete-v1.json`

An object: `cases` `{name, chats, delete, removes}`, `chats` being `{id, parent?}` (`parent` = `child.parentChatId`) and `removes` the ids a delete of `delete` tombstones, in order (the chat, then breadth first). The file's `about` states the rules.

### `sealed-writes-v1.json`

An object: `cases` `{name, kind, rowState, set, write, held, dropped}`: a write `set` to a row of `kind` whose key row is in `rowState`, by a device with no write key; `write` is what goes out now, `held` the fields that wait for the key, `dropped` those left out. The file's `about` states the rules.

### `workspace-topics-v1.json`

An object: `rows` holds `{name, kind, fields, expect}` (a registry row as
written and what a reader derives), `threads` chat markers, `posts` topic
posts, `timeline` `{bot, segments, expect}` with `[kind, id]` items, then
`decisionsOrder`, `searchHits`, `cut` `{idleMinutes, entries, expect}` (inclusive
`[from, to]` entry indexes), `quotes` `{messages, quote, expect}` and `labels`
(the words a card and a divider say: `quiet`, `spans`, `dividers`, `reasons`,
`counts`, in the owner's `utcOffsetMinutes`). The file's `about` states the rules.

### `work-v2-v1.json`

An object pinning the Work v2 contract (`docs/design/work-v2.md`): `wireCompat`
(`BotWork` decode/re-serialize defaults for `kind`, `contextEntryId`,
`worktree`), `steerTarget` (`BotWork::steer_target_chat_id` for `Delegate` vs
`Orchestrate`), `spineProjection` (`topic_spine_children` for mixed `Delegate` +
`Orchestrate` rows), `displayLabels` (single-task-aware `progress_badge`,
`step_count_label`, `card_subtitle`, `phase_summary`, `running_step_summary`),
and `historyProjection` (`topic_works`, `topic_work_groups`,
`all_work_entries`).

### `command-templates-v1.json`

An object, generated from Pi's own functions: `parse` holds `{input, expect}`
(`parseCommandArgs`: the argument list), `substitute` `{template, args, expect}`
(`substituteArgs`), and `expand` `{body, args, expect}` (a custom command's body
with the text typed after its name).

### `goal-strip-v1.json`

An object; `cases` holds `{name, frame, expect}`: `frame` is a `WatchChatGoal`
frame `{goal, status, automaticLimit}` and `expect` the strip
`{objective, status, detail, actions}` (`null`: no strip). The file's `about`
states the rule.

### `artifact-patch-v1.json`

An object; `apply` holds `{name, base, patch, code, applied, total}`: applying
`patch` (SEARCH/REPLACE hunks) to `base` gives `code`, with `applied` of its
`total` complete hunks taking. Matching is on UTF-8 bytes.

### `git-refs-v1.json`

An object; `detect` holds `{name, text, inCode, expect}`: finding the refs in
`text` — a prose run, or one whole inline code span when `inCode` — gives
exactly `expect`, in text order. Each expectation is
`{match, kind, repo?, number?, sha?}`:

- `match`: the matched substring. No offset unit is shared (Rust reports UTF-8
  byte ranges); compare the substrings, in order.
- `kind`: `issue` (an issue or pull request number; GitHub numbers both from one
  sequence) or `commit`.
- `repo`: the `owner/name` the ref names itself; absent means the chat's
  checkout (a bare `#123` or SHA, detected only in chats with one).
- `number` for `issue`; `sha` (lowercase) for `commit`.

The rules themselves are documented once, in the Rust module's header.

### `file-previews-v1.json`

An object; its `description` is the full spec (cleaning and resolving paths
follows `image-sources-v1.json`).

- `caps`: `{tableReadBytes, tableRows, columnChars, pdfMaxBytes, videoMaxBytes,
  htmlMaxBytes}` (bytes, rows, characters).
- `kinds`: `{name, path, expect: {kind}}` — `kind(path)` is one of `csv`, `tsv`,
  `pdf`, `video`, `html`, `svg`, `none`.
- `table`: `{name, text, delimiter, complete, expect: {header, columns?, rows,
  totalRows, truncated}}` — parsing `text` (`complete: false`: only the file's
  head was read) gives exactly `expect`; `columns` is present only with
  `header: true`.
- `lines`: `{name, line, src}` — the file a path-only paragraph previews, or
  `null`.

### `device-trust-v1.json`

Generated by `crates/trust/tests/vectors.rs` (`UPDATE_VECTORS=1`), which also
fails when the file is stale. Byte strings are lowercase hex.

- `devices`: `{signSecret, dhSecret, public, fingerprint}` — the keys derive
  `public.signPub` / `public.dhPub`.
- `chain`: `entries` (each with its `signingBytes` and `hash`), and the
  `members`, `removed`, `requirePaired` and `receiveOnly` that replaying them
  yields.
- `invalidChains`: `{name, reason, entries}` — replay must refuse with exactly
  `reason`.
- `pairing`: `input` normalizes to `display`; `mailbox`; `join` and `welcome`
  MACs for `chain` device C.
- `noise`: the client's first message and the host's reply under fixed
  ephemeral keys, then `messages` in order: client messages give `fragments`
  (or their `fragmentSha256`), host fragments open to `plaintext[i] = i % 251`
  of `plaintextLen` bytes.

### `e2e-keys-v1.json`

Generated by `crates/e2e/tests/it/vectors.rs` (`UPDATE_VECTORS=1`), which also fails when
the file is stale. Byte strings are lowercase hex; record fields keep their wire
encoding (base64url without padding for `prev` and `ct`).

- `devices` (secrets and public records) and `chain.entries`: desktop A founds the
  group, adds desktop B, the iPhone and a receive-only box R, then removes B (entry 6;
  `beforeRemoval` is the chain length before it).
- `accountKeys` `{version, key, commit}`; `records` `{record, signingBytes, ringNonce}`
  (v1 minted at chain length 6, v2 at 7 with v1 in `prev`).
- `envelopes` `{envelope, signingBytes, info, ikmE, opener, key}`: Rust seals with a
  fixed `ikmE` (CryptoKit can't take one); every implementation checks the signing
  bytes and the signature, and opens with `opener`'s secret to `key`.
- `unlock`: the newest envelope for `opener`, then the ring walk, gives `ring`.
- `handover` (who is owed a v1 envelope before the removal), `rotation` (who v2 is
  sealed to), `hpkeRfc9180` (RFC 9180 A.2.1, first encryption).
- `recovery`: `rfc9106` (§5.3 Argon2id with secret and associated data),
  `passphrases` `{input, normalized, valid}`, `derivation` (passphrase → seed →
  secret → public), `record`.
- `policy`: `records` and `readiness` `{name, input, expect}`.
- `refusals` `{name, check, item, reason}`: `check` is `record`, `envelope`, `open`
  (with `opener`), `recovery`, `policy` or `passphrase` (with `passphrase`).

### `e2e-rows-v1.json`

Generated by the same test. `keys` are named (`ck`, `wk`, `store`, and `impostor`,
the chat key's id with other bytes).

- `seal` `{name, key, nonce, binding, plaintext, aad, envelope}`: one per kind; sealing
  gives `envelope` byte for byte and opening gives `plaintext` back.
- `open` `{name, binding, envelope, keys, reason, headerReason}`: opening with `keys`
  refuses with `reason` (`null`: opens); the header check alone (the Edge's) gives
  `headerReason`.
- `wraps` (a chat key under AK v2, its refusals, a row's `e2e` field), `checkpoints`
  (the plaintext layouts and the checkpoint–frontier pairs).
- `registryFields`: `table` (every row kind, its key and each field sealed with its
  stand-in or plain), `seal` (a row's fields → stand-ins, the sealed names and the row
  Rust wrote, with each field's nonce), `read` (`unsealFields` cases including the
  §6.2 rule) and `units` (a sealed value's UTF-16 size).

### `command-signing-v1.json`

Generated by `crates/doc/tests/it/command_vectors.rs` (`UPDATE_VECTORS=1`).
`cases`: `{name, chatId, fields, signingBytes}` — encoding the entry `fields`
for `chatId` gives `signingBytes` (hex). Values are tagged so the integer /
double split survives JSON: `{"null": true}`, `{"bool": b}`, `{"i64": "n"}`
(a decimal string), `{"double": x}`, `{"string": s}`, `{"binary": hex}`,
`{"list": [...]}`, `{"map": {...}}`. The first case is an entry as the engine
writes it; the second covers every type, key ordering by bytes and the
fields the signature leaves out; the third is a `launch` record.

### `notification-semantics-v1.json`

An object pinning the unified Phase 1 notification contract (docs/design/notifications.md):

- `constants`: `shortRunMs` (30 000), `projectNameMaxChars` (64), `titleSeparator` (`" · "`), `goalAskPrefix` (`"goal:"`).
- `eventKinds`: the 22 semantic event kinds with their legacy `kind` (`completed | failed | input`) and short semantic `label`; `sourceKinds` (5); `itemKinds` (5).
- `classification`: `{name, input, expect}` — tagged `trigger` (`session | plan | approval | review | routine`) → `{eventKind, sourceKind, legacyKind, itemKind}`.
- `projectNameSanitization`: `{name, raw, workspace, expect}` — whitespace flattening, `Cc` control-char stripping, 64-scalar cap with `'…'`, empty/workspace omission.
- `apnsAlert`: `{name, input, expect}` — `{kind, eventKind, sourceKind, workspace, projectName}` → `{title, body, projectName}` (including legacy fallback when `eventKind` is `null`).
- `gating`: `{name, input, expect}` — `{eventKind, sourceKind, projectId, child, standingRoutine, durationMs, settings}` → `{allow, reason}` covering `once` reminders, standing vs topic-scoped routines, failures, subagent outcomes vs asks, action-required notices, `SHORT_RUN_MS`, and muted projects/workspaces.

## Where the loaders run

| Language | How it reads the file | Runs in |
| --- | --- | --- |
| Rust | `include_str!` from the test module | `cargo test` (the `rust` and `macos` stages of `scripts/check.sh`) |
| TypeScript | JSON import in the vitest unit tests | `npm --prefix apps/edge test` (the `edge` stage) |
| Swift | `TestSupport.repoRoot()` + the path | `CypherTests` (the `ios` stage; CI's iOS job runs on changes under `protocol/`) |
