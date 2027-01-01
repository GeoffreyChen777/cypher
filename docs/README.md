# Documentation

[README](../README.md) introduces the product and [Architecture](architecture.md) explains
how it works. Everything else is grouped here by who reads it.

## Features — using Cypher

- [Linux setup](features/linux-setup.md) — installing, updating and repairing a headless Linux device.
- [Chat appearance](features/chat-appearance.md) — chat fonts, colors, spacing and wide-screen mode.
- [Appearance colors](features/appearance-colors.md) — app themes and Terminal, Git and Sidebar color overrides.
- [Files](features/files.md) — the desktop file manager: tree, file operations, previews.
- [Artifacts](features/artifacts.md) — pages the agent writes in the chat, opened in the side panel.
- [Git diff layouts](features/git-diff.md) — unified and side-by-side diffs in the Git pane.
- [Turn changes](features/turn-changes.md) — the files each round of a conversation changed, and their diffs.
- [Moving sessions](features/session-migration.md) — moving a session, or a project's sessions, to another project on any device.
- [Moving a workspace](features/workspace-migration.md) — moving a workspace to another host device in place.
- [Context recovery](features/context-recovery.md) — restarting a failed turn with supplementary context a model writes.
- [System prompt](features/system-prompt.md) — your instructions, added to every Pi chat on a device.
- [MCP settings](features/mcp-settings.md) — adding MCP servers to a device's Pi runtime.
- [iOS Files / Changes](features/ios-workspace-browser.md) — the iPhone's read-only file and change browser.

## Design — how a subsystem works and why

- [chat2 sync](design/chat2-sync.md) — session docs over the append-only chat2 row protocol.
- [Registry sync](design/registry-sync.md) — the workspace index as LWW rows instead of a CRDT.
- [Deleting a chat's cloud data](design/cloud-delete.md) — every per-chat object on the Edge, and the registry's deferred wipe of a deleted chat's room and R2 objects.
- [Durable Object cost](design/do-cost.md) — Durable Object request and write-amplification attribution, Wave 1–3 cost cuts, storm guards, and local billing measurements.
- [Durable Object cost Wave 3 migration](design/do-cost-wave3-migration.md) — Wave 3 wire contracts (`FRAME.stream`/`peers`, `conn_presence`), preserved `PushDevice`/`TrustRoom` boundaries, mixed-version compatibility matrix, local measurements, and phased retirement plan.
- [Unix IPC](design/unix-ipc.md) — the private local engine transport, sockets and data directories.
- [Workspace layout](design/workspace-layout.md) — the desktop's sidebar plus tiled session workspace.
- [Syntax highlighting](design/syntax-highlighting.md) — the tree-sitter highlighter in `cypher-syntax`.
- [Notifications](design/notifications.md) — session-targeted mobile notifications.
- [Pi RPC harness](design/pi-rpc.md) — how the engine drives Pi over its native RPC protocol.
- [Runtimes](design/runtimes.md) — Pi for model providers, a native Agent SDK session per chat for the Claude subscription: interface, policy service, Cypher tools, phased plan (design, not built).
- [Commands](design/commands.md) — one command table for every runtime: what the engine owns, `/goal` and `ask_user` in Cypher, custom commands (design, not built).
- [Permission control](design/permission-control.md) — zones, the Landstrip bash sandbox and elevation approval.
- [Agent bots](design/agent-bots.md) — coordinator bots over a user's projects: permissions by origin, orchestration, memory, routines and the cross-user network (local read-only bots built).
- [Workspace chat in topics](design/workspace-segments.md) — a workspace's chat cut into topics: one chat doc each, an index, the state digest, the owner's decisions, lazy history and search (design, not built).
- [End-to-end encrypted chats](design/e2e-chats.md) — per-chat encryption the Edge can't read: account and chat keys over the trust group, the recovery passphrase, the `e2e1` rooms and the stub shipped clients see, sealed registry fields, conversion and rollout (design, not built).
- [Memory](design/memory.md) — what agents learn and keep, as synced markdown stores (You, Project, Workspace, role): injected `MEMORY.md`, the memory tool, history search, held writes after untrusted content, and nightly consolidation.
- [Computer Use v1](design/computer-use.md) — local macOS 14+ desktop inspection, ScreenCaptureKit screenshots, bounded AX/CGEvent actions, PID self-block, sensitive-app blocklist, per-app approvals, physical `Esc` abort, and click-through HUD.

## Development — working on the code

- [Development](development/README.md) — repository map, crate layering, conventions and `scripts/check.sh`.
- [Local Edge development](development/local-edge.md) — running the Edge locally and pointing engines and iOS at it.
- [Edge](../apps/edge/README.md) — the Worker's layout, handler chain, conventions and tests.
- [Pi runtime](../pi-runtime/README.md) — the bundle spec: layout, test tiers and updating it.
- [Cross-language mirrors](../protocol/README.md) — code mirrored across Rust, TypeScript and Swift, and the shared test vectors.

## Operations — releasing and running the service

- [CI/CD operations](operations/ci-cd.md) — workflows, independent platform releases, credentials and recovery.
- [iOS release](operations/ios-release.md) — TestFlight preparation and the publication boundary.
- [Cloudflare billing and measurement](operations/cloudflare-billing.md) — measuring Edge cost, watching the bill, release retention.
- [Orphan sweep](operations/orphan-sweep.md) — finding and deleting cloud data of chats nobody has: dry run, report, delete, verify.

## Releases

[releases/](releases/) holds the release notes, one file per version.
