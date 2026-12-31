//! Short-lived in-process bridge to the embedded desktop. No filesystem lookup,
//! RPC, synced image, or fallback to a path supplied by a tool or a peer.

use std::collections::VecDeque;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use crate::util::lock;

const TTL: Duration = Duration::from_secs(120);
const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_COUNT: usize = 16;

struct Preview {
    handle: String,
    chat: String,
    run: String,
    owner: Option<(String, String)>,
    bytes: Arc<[u8]>,
    expires: Instant,
}

static CACHE: LazyLock<Mutex<VecDeque<Preview>>> = LazyLock::new(Default::default);

fn prune(cache: &mut VecDeque<Preview>) {
    let now = Instant::now();
    cache.retain(|p| p.expires > now);
    while cache.len() > MAX_COUNT || cache.iter().map(|p| p.bytes.len()).sum::<usize>() > MAX_BYTES
    {
        cache.pop_front();
    }
}

pub(super) fn stage(chat: &str, run: &str, bytes: &[u8]) -> String {
    let handle = format!("cu-preview:{}", uuid::Uuid::new_v4());
    if bytes.is_empty() || bytes.len() > MAX_BYTES {
        return handle;
    }
    let mut cache = lock(&CACHE);
    cache.push_back(Preview {
        handle: handle.clone(),
        chat: chat.into(),
        run: run.into(),
        owner: None,
        bytes: Arc::from(bytes),
        expires: Instant::now() + TTL,
    });
    prune(&mut cache);
    if let Ok(rt) = tokio::runtime::Handle::try_current() {
        rt.spawn(async {
            tokio::time::sleep(TTL).await;
            prune(&mut lock(&CACHE));
        });
    }
    handle
}

/// Bind exactly once, on the engine's actual ToolResult, not from caller-provided metadata.
pub(crate) fn claim(handle: &str, chat: &str, run: &str, device: &str, entry: &str) -> bool {
    let mut cache = lock(&CACHE);
    prune(&mut cache);
    let Some(p) = cache
        .iter_mut()
        .find(|p| p.handle == handle && p.chat == chat && p.run == run)
    else {
        return false;
    };
    let owner = (device.to_owned(), entry.to_owned());
    p.owner.get_or_insert_with(|| owner.clone()) == &owner
}

pub fn lookup(handle: &str, chat: &str, device: &str, entry: &str) -> Option<Arc<[u8]>> {
    if chat.is_empty() || device.is_empty() || entry.is_empty() {
        return None;
    }
    let mut cache = lock(&CACHE);
    prune(&mut cache);
    let preview = cache.iter().find(|p| {
        p.handle == handle
            && p.chat == chat
            && p.owner
                .as_ref()
                .is_some_and(|(d, e)| d == device && e == entry)
    })?;
    Some(preview.bytes.clone())
}

pub fn is_live(handle: &str) -> bool {
    let mut cache = lock(&CACHE);
    prune(&mut cache);
    cache
        .iter()
        .any(|p| p.handle == handle && p.owner.is_some())
}

/// Register already-owned pixels for a local entry (also used by in-process UI fixtures).
pub fn register_local(chat: &str, device: &str, entry: &str, bytes: &[u8]) -> String {
    let handle = stage(chat, "", bytes);
    claim(&handle, chat, "", device, entry);
    handle
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_requires_actual_run_device_chat_and_turn_and_expires() {
        let token = stage("a", "run", &[1, 2, 3]);
        assert!(lookup(&token, "a", "dev", "turn").is_none());
        assert!(!claim(&token, "a", "another", "dev", "turn"));
        assert!(claim(&token, "a", "run", "dev", "turn"));
        assert!(!claim(&token, "a", "run", "dev", "new"));
        assert_eq!(&*lookup(&token, "a", "dev", "turn").unwrap(), &[1, 2, 3]);
        for (chat, device, entry) in [
            ("b", "dev", "turn"),
            ("a", "", "turn"),
            ("a", "remote", "turn"),
            ("a", "dev", "new"),
        ] {
            assert!(lookup(&token, chat, device, entry).is_none());
        }
        lock(&CACHE)
            .iter_mut()
            .find(|p| p.handle == token)
            .unwrap()
            .expires = Instant::now();
        assert!(lookup(&token, "a", "dev", "turn").is_none());
    }
}
