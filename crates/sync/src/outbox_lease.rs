//! One live chat client per document's outbox.
//!
//! A chat's queued batches (`chat_outbox`) are loaded, pushed and retired by
//! the [`crate::ChatClient`] of that chat. Two clients over one outbox each
//! load the same queue; whichever ACK lands first retires the row, and the
//! other client is left with a queued batch the outbox no longer has. In
//! 0.4.12 that happened on every room switch of an encrypted chat (`chat2` →
//! `e2e1`): the host dropped the old client and started the new one at once,
//! while the old client's HTTPS task (which outlived it) was still pushing
//! the queue. See `docs/development/e2e-sync-wedge.md`.
//!
//! [`OutboxLeases`] makes the rule a mechanism instead of a convention: a
//! client takes its document's lease BEFORE it loads the outbox, and every
//! task of that client (its actor and any HTTPS cycle) holds the lease until
//! it has stopped. A second client for the same document waits for it.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;

use crate::lock;

/// The outbox leases of one store, keyed by document id.
#[derive(Default)]
pub struct OutboxLeases {
    held: Mutex<HashSet<String>>,
    released: Notify,
}

/// The right to run one document's outbox: load its queued batches into a
/// client, push them and retire them. Dropping it gives it back.
pub struct OutboxLease {
    leases: Arc<OutboxLeases>,
    doc_id: String,
}

impl OutboxLeases {
    /// The lease of `doc_id`, or `None` while another holder has it.
    pub fn try_acquire(self: &Arc<Self>, doc_id: &str) -> Option<OutboxLease> {
        lock(&self.held)
            .insert(doc_id.to_string())
            .then(|| OutboxLease {
                leases: self.clone(),
                doc_id: doc_id.to_string(),
            })
    }

    /// The lease of `doc_id`, once its current holder (a previous client of
    /// the same document) has stopped.
    pub async fn acquire(self: &Arc<Self>, doc_id: &str) -> OutboxLease {
        loop {
            // Registered before the check, so a release between the check
            // and the wait still wakes this waiter.
            let released = self.released.notified();
            tokio::pin!(released);
            released.as_mut().enable();
            if let Some(lease) = self.try_acquire(doc_id) {
                return lease;
            }
            released.await;
        }
    }

    /// Whether some client holds `doc_id`'s outbox now.
    pub fn is_held(&self, doc_id: &str) -> bool {
        lock(&self.held).contains(doc_id)
    }
}

impl OutboxLease {
    pub fn doc_id(&self) -> &str {
        &self.doc_id
    }
}

impl Drop for OutboxLease {
    fn drop(&mut self) {
        lock(&self.leases.held).remove(&self.doc_id);
        self.leases.released.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_second_holder_waits_until_the_first_lets_go() {
        let leases = Arc::new(OutboxLeases::default());
        let first = leases.try_acquire("doc").unwrap();
        assert!(leases.try_acquire("doc").is_none());
        assert!(leases.try_acquire("other").is_some(), "per document");
        let waiter = tokio::spawn({
            let leases = leases.clone();
            async move { leases.acquire("doc").await.doc_id().to_string() }
        });
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished());
        drop(first);
        assert_eq!(waiter.await.unwrap(), "doc");
        assert!(!leases.is_held("doc"), "the waiter's lease dropped with it");
    }
}
