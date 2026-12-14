//! Which chats a chat's delete removes (`protocol/vectors/chat-delete-v1.json`,
//! docs/design/cloud-delete.md §2): the chat and every chat below it through
//! `child.parentChatId`, at any depth (subagents of subagents, a bot
//! thread's subagents). The desktop's `Mutate deleteChat` and the phone's
//! delete tombstone all of them in one batch; the iOS twin is
//! `chatAndDescendants` in `apps/ios/Cypher/Sync/WorkspaceStore.swift`.

use std::collections::HashSet;

/// `root`, then every chat whose parent chain reaches it, breadth first,
/// each level in the order of `chats` (`(id, parentChatId)` pairs). `root`
/// is first even when `chats` doesn't list it (a row this device never
/// had), and a parent cycle ends at the first chat met twice.
pub fn chat_and_descendants<'a>(
    root: &str,
    chats: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
) -> Vec<String> {
    let edges: Vec<(&str, &str)> = chats
        .into_iter()
        .filter_map(|(id, parent)| parent.map(|parent| (id, parent)))
        .collect();
    let mut out = vec![root.to_string()];
    let mut seen: HashSet<String> = HashSet::from([root.to_string()]);
    let mut next = 0;
    while next < out.len() {
        let parent = out[next].clone();
        next += 1;
        for (id, _) in edges.iter().filter(|(_, p)| *p == parent) {
            if seen.insert((*id).to_string()) {
                out.push((*id).to_string());
            }
        }
    }
    out
}
