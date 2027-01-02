//! Registry wire frames (JSON text) — the Rust side of
//! `apps/edge/src/registry/registry-room.ts`; the two change together.

use std::collections::HashMap;

use cypher_doc::{RegistryRow, RowOp};
use serde::{Deserialize, Serialize};

/// Hello capability: this client understands the `trust` frame (chain-head
/// pushes, T1 in docs/design/do-cost.md). The room sends that frame only to
/// sockets that declared it, because a client redials on a frame type it
/// does not know; an older room ignores the field.
pub const CAP_TRUST: &str = "trust";

/// Hello capability: this client reads and writes end-to-end encrypted
/// chats (docs/design/e2e-chats.md §8.2). The room records it per device and
/// answers such a hello with `state.clients`, the readiness rule's input.
pub const CAP_E2E: &str = cypher_e2e::policy::CAP_E2E;

/// Hello capability: this client sends notification `event` / `activity`
/// reports over the registry socket (`notify` / `notified`, N2 in
/// docs/design/do-cost.md). The room answers `state.notify = true` only when
/// negotiated; older rooms omit it and clients fall back to HTTP.
pub const CAP_NOTIFY: &str = "notify";

/// Hello capability: connection-derived presence (`presence_gone` /
/// `presence_mode`, W3-5). Older rooms omit `state.connPresence` and
/// `state.legacyPeers`, so clients fall back to the 15s/45s beat cadence.
pub const CAP_CONN_PRESENCE: &str = "conn_presence";

/// Hello capability: oversized WS `state` handoff via `state_paged` +
/// paginated `GET /rows?paged=1`, followed by re-sending `hello` on the same
/// WebSocket. Older rooms ignore the capability and send a normal `state`.
pub const CAP_PAGED_SYNC: &str = "paged_sync";

/// Every capability this client declares.
pub const CAPS: &[&str] = &[
    CAP_TRUST,
    CAP_E2E,
    CAP_NOTIFY,
    CAP_CONN_PRESENCE,
    CAP_PAGED_SYNC,
];

fn default_true() -> bool {
    true
}

#[derive(Serialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum ClientFrame<'a> {
    Hello {
        cursor: Option<u64>,
        device: &'a str,
        caps: &'a [&'a str],
    },
    Push {
        batch: &'a str,
        ops: &'a [RowOp],
    },
    Presence {
        at: i64,
        /// The viewport's periodic activity refresh, piggybacked. This frame
        /// already flows every 15s and bills 20:1, so carrying the refresh
        /// here is free, where the identical report over HTTP cost a whole
        /// billable request. Transitions still go over HTTP — only they need
        /// the reply.
        #[serde(skip_serializing_if = "Option::is_none")]
        activity: Option<&'a serde_json::Value>,
    },
    /// Notification `event` or `activity` report over the registry socket (N2).
    Notify {
        id: &'a str,
        path: &'a str,
        body: &'a serde_json::Value,
    },
    Probe,
}

#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum ServerFrame {
    State {
        seq: u64,
        full: bool,
        #[serde(rename = "gcFloor", default)]
        gc_floor: u64,
        rows: Vec<RegistryRow>,
        #[serde(default)]
        presence: HashMap<String, i64>,
        /// The user's trust chain length, when the room knows it. Absent from
        /// rooms that predate chain-head pushes.
        #[serde(default)]
        trust: Option<TrustHead>,
        /// Devices the room saw say hello lately, with their caps; sent to
        /// hellos that declared [`CAP_E2E`]. Absent from older rooms.
        #[serde(default)]
        clients: Option<Vec<cypher_e2e::policy::ClientSeen>>,
        /// True when the room negotiated [`CAP_NOTIFY`] and accepts `notify`
        /// frames on this socket (N2). Omitted by older rooms.
        #[serde(default)]
        notify: bool,
        /// True when the room negotiated [`CAP_CONN_PRESENCE`] and derives
        /// peer liveness from live WebSockets (W3-5). Omitted by older rooms.
        #[serde(rename = "connPresence", default)]
        conn_presence: bool,
        /// True while any other ready peer lacks [`CAP_CONN_PRESENCE`], or
        /// when talking to an older room that omits the field (defaults to
        /// `true` so older rooms stay on 15s/45s cadence).
        #[serde(rename = "legacyPeers", default = "default_true")]
        legacy_peers: bool,
    },
    /// Server deferred an oversized `state` reply to paginated HTTPS
    /// (`GET /rows?paged=1`, sent only to sockets that declared
    /// [`CAP_PAGED_SYNC`]). The socket remains unready until the client finishes
    /// paging over HTTPS and re-sends `hello(cursor: base_seq)` on the same WS.
    #[serde(rename = "state_paged")]
    StatePaged {
        seq: u64,
        full: bool,
        #[serde(rename = "gcFloor", default)]
        gc_floor: u64,
    },
    Rows {
        seq: u64,
        rows: Vec<RegistryRow>,
    },
    Ack {
        batch: String,
        seq: u64,
        #[allow(dead_code)]
        applied: u64,
    },
    Presence {
        device: String,
        at: i64,
    },
    /// A remote device's last ready WebSocket closed on the room (sent only to
    /// sockets with [`CAP_CONN_PRESENCE`], W3-5). Mark the peer offline
    /// immediately rather than waiting out the safety TTL.
    #[serde(rename = "presence_gone")]
    PresenceGone {
        device: String,
        at: i64,
    },
    /// Whether any other connected peer lacks [`CAP_CONN_PRESENCE`] flipped
    /// (sent only to sockets with [`CAP_CONN_PRESENCE`], W3-5).
    #[serde(rename = "presence_mode")]
    PresenceMode {
        #[serde(rename = "legacyPeers")]
        legacy_peers: bool,
    },
    #[serde(rename = "probe-ok")]
    ProbeOk {
        #[allow(dead_code)]
        seq: u64,
    },
    Error {
        code: String,
        message: String,
    },
    /// Reply to a [`ClientFrame::Notify`] request, sent to the requesting
    /// socket only (N2). Carries the exact HTTP status and JSON body that
    /// `POST /registry/:org/notifications/{event,activity}` would return.
    Notified {
        id: String,
        status: u16,
        body: serde_json::Value,
    },
    /// The user's trust chain or E2E key records changed (sent only to sockets
    /// with [`CAP_TRUST`]; `e2e` is populated for sockets that also declared
    /// [`CAP_E2E`]). A hint: the client still reads and verifies over HTTPS.
    Trust {
        length: u64,
        #[serde(default)]
        e2e: Option<E2eHead>,
    },
}

/// The account's E2E state head as TrustRoom and RegistryRoom report it
/// (`apps/edge/src/trust/trust-e2e.ts` `E2eHead`, T2).
#[derive(Deserialize, Serialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct E2eHead {
    /// Newest account-key version, 0 = none.
    pub keys: u32,
    /// Recovery record revision, 0 = none.
    #[serde(rename = "recoveryRev")]
    pub recovery_rev: u64,
    /// Policy record revision, 0 = none.
    #[serde(rename = "policyRev")]
    pub policy_rev: u64,
    /// Monotonic counter bumped by every accepted E2E record change.
    pub rev: u64,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrustHead {
    pub length: u64,
    #[serde(default)]
    pub e2e: Option<E2eHead>,
}

// ── transport plumbing (text-frame sibling of chat_client's BinPipe) ───────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_declares_the_trust_capability() {
        let hello = serde_json::to_value(ClientFrame::Hello {
            cursor: Some(4),
            device: "dev-a",
            caps: CAPS,
        })
        .unwrap();
        assert_eq!(
            hello,
            serde_json::json!({"t":"hello","cursor":4,"device":"dev-a","caps":["trust","e2e1","notify","conn_presence","paged_sync"]})
        );
    }

    #[test]
    fn state_paged_frame_parses() {
        let paged: ServerFrame = serde_json::from_str(
            r#"{"t":"state_paged","seq":909377,"full":true,"gcFloor":624399}"#,
        )
        .unwrap();
        assert!(matches!(
            paged,
            ServerFrame::StatePaged {
                seq: 909377,
                full: true,
                gc_floor: 624399,
            }
        ));
        let delta_paged: ServerFrame =
            serde_json::from_str(r#"{"t":"state_paged","seq":12,"full":false}"#).unwrap();
        assert!(matches!(
            delta_paged,
            ServerFrame::StatePaged {
                seq: 12,
                full: false,
                gc_floor: 0,
            }
        ));
    }

    #[test]
    fn conn_presence_state_and_frames_parse_with_legacy_defaults() {
        let state: ServerFrame = serde_json::from_str(
            r#"{"t":"state","seq":1,"full":true,"rows":[],"connPresence":true,"legacyPeers":false}"#,
        )
        .unwrap();
        assert!(matches!(
            state,
            ServerFrame::State {
                conn_presence: true,
                legacy_peers: false,
                ..
            }
        ));
        let legacy: ServerFrame =
            serde_json::from_str(r#"{"t":"state","seq":1,"full":true,"rows":[]}"#).unwrap();
        assert!(matches!(
            legacy,
            ServerFrame::State {
                conn_presence: false,
                legacy_peers: true,
                ..
            }
        ));
        let gone: ServerFrame =
            serde_json::from_str(r#"{"t":"presence_gone","device":"mac-b","at":42000}"#).unwrap();
        assert!(matches!(
            gone,
            ServerFrame::PresenceGone { ref device, at: 42000 } if device == "mac-b"
        ));
        let mode: ServerFrame =
            serde_json::from_str(r#"{"t":"presence_mode","legacyPeers":true}"#).unwrap();
        assert!(matches!(
            mode,
            ServerFrame::PresenceMode { legacy_peers: true }
        ));
    }

    #[test]
    fn notify_and_notified_frames_round_trip() {
        let body = serde_json::json!({"chatId": "c1", "status": "idle"});
        let req = serde_json::to_value(ClientFrame::Notify {
            id: "n-1",
            path: "event",
            body: &body,
        })
        .unwrap();
        assert_eq!(
            req,
            serde_json::json!({"t":"notify","id":"n-1","path":"event","body":{"chatId":"c1","status":"idle"}})
        );
        let reply: ServerFrame = serde_json::from_str(
            r#"{"t":"notified","id":"n-1","status":200,"body":{"ok":true,"queued":true}}"#,
        )
        .unwrap();
        assert!(matches!(
            reply,
            ServerFrame::Notified {
                ref id,
                status: 200,
                ref body,
            } if id == "n-1" && body["ok"] == true && body["queued"] == true
        ));
        let state: ServerFrame =
            serde_json::from_str(r#"{"t":"state","seq":1,"full":true,"rows":[],"notify":true}"#)
                .unwrap();
        assert!(matches!(state, ServerFrame::State { notify: true, .. }));
        let legacy: ServerFrame =
            serde_json::from_str(r#"{"t":"state","seq":1,"full":true,"rows":[]}"#).unwrap();
        assert!(matches!(legacy, ServerFrame::State { notify: false, .. }));
    }

    #[test]
    fn trust_frame_and_state_trust_parse() {
        let frame: ServerFrame = serde_json::from_str(r#"{"t":"trust","length":7}"#).unwrap();
        assert!(matches!(
            frame,
            ServerFrame::Trust {
                length: 7,
                e2e: None
            }
        ));
        let frame_e2e: ServerFrame = serde_json::from_str(
            r#"{"t":"trust","length":7,"e2e":{"keys":2,"recoveryRev":1,"policyRev":3,"rev":9}}"#,
        )
        .unwrap();
        assert!(matches!(
            frame_e2e,
            ServerFrame::Trust {
                length: 7,
                e2e: Some(E2eHead {
                    keys: 2,
                    recovery_rev: 1,
                    policy_rev: 3,
                    rev: 9,
                }),
            }
        ));
        let state: ServerFrame = serde_json::from_str(
            r#"{"t":"state","seq":1,"full":true,"gcFloor":0,"rows":[],"presence":{},"trust":{"length":3}}"#,
        )
        .unwrap();
        assert!(matches!(
            state,
            ServerFrame::State {
                trust: Some(TrustHead {
                    length: 3,
                    e2e: None
                }),
                ..
            }
        ));
        let state_e2e: ServerFrame = serde_json::from_str(
            r#"{"t":"state","seq":1,"full":true,"gcFloor":0,"rows":[],"presence":{},"trust":{"length":3,"e2e":{"keys":1,"recoveryRev":2,"policyRev":0,"rev":5}}}"#,
        )
        .unwrap();
        assert!(matches!(
            state_e2e,
            ServerFrame::State {
                trust: Some(TrustHead {
                    length: 3,
                    e2e: Some(E2eHead {
                        keys: 1,
                        recovery_rev: 2,
                        policy_rev: 0,
                        rev: 5,
                    }),
                }),
                ..
            }
        ));
    }

    #[test]
    fn state_from_a_room_without_chain_heads_has_no_trust() {
        let state: ServerFrame =
            serde_json::from_str(r#"{"t":"state","seq":1,"full":true,"rows":[]}"#).unwrap();
        assert!(matches!(
            state,
            ServerFrame::State {
                trust: None,
                clients: None,
                ..
            }
        ));
    }

    #[test]
    fn state_carries_the_clients_the_room_saw() {
        let state: ServerFrame = serde_json::from_str(
            r#"{"t":"state","seq":1,"full":true,"rows":[],"clients":[{"device":"ios-1","at":5,"caps":["trust","e2e1"]},{"device":"dev-old","at":4}]}"#,
        )
        .unwrap();
        let ServerFrame::State {
            clients: Some(clients),
            ..
        } = state
        else {
            panic!("no clients");
        };
        assert_eq!(clients[0].caps, ["trust", "e2e1"]);
        assert!(clients[1].caps.is_empty());
    }
}
