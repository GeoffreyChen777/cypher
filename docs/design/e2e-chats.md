# End-to-end encrypted chats

Status: design (step 1 of the plan "End-to-end encryption", 2026-11-29). Step 2, the crypto
core, is built (`crates/e2e`, the iOS `Sync/E2E*.swift`, `apps/edge/src/e2e/e2e-records.ts`;
what it settled: "Step 2 as built" in §13). Steps 3 and 4 wired it into the engine, the
Edge and both clients, step 5 part A built conversion ("as built" notes in §13), and step 5
part B ran every gate and the live test ("Step 5: verification" in §13). Not deployed or
released.

A chat can be **encrypted**: its transcript, its registry text (title, preview, questions,
subagent tasks) and everything a workspace derives from it are stored on the Edge only as
ciphertext under a key the Edge never holds. Old chats stay as they are; new chats are
encrypted by default once every device the owner uses can read them; any chat can be
converted.

## 0. Owner decisions and decided defaults

Owner decisions (2026-11-29, not reopened here):

| # | Decision |
|---|---|
| O1 | Encryption is **per chat**. Old chats stay plaintext, new chats are encrypted, the owner can convert any chat. |
| O2 | New chats are encrypted **by default** once all of the owner's active devices support it; it can be turned on by hand before that. |
| O3 | Key recovery is **option B**: a new device is approved by an existing one, or unlocked with a recovery passphrase the owner sets. The server stores only passphrase-wrapped keys. Rejected: a server-held key (A, not real E2E) and devices-only (C). |
| O4 | A workspace's main chat and all its topics count as chats. |
| O5 | Threat model: this protects against Cloudflare and us (the Edge operator). The host device and the model providers still see plaintext. |

Defaults decided in this document (each is argued in its section; the ones the owner may
want to change are in §15):

| Area | Default |
|---|---|
| Key hierarchy | Account key (AK, versioned) → per-chat content key (CK) and per-workspace key (WK), each wrapped by an AK version (§3) |
| Key distribution | AK sealed with HPKE to each trust-group member's X25519 key, signed by the writing member, stored in the user's TrustRoom (§3.3, §3.9) |
| Who gets the key | Every full-control member, automatically (pairing is the approval); receive-only members only after the owner allows it (§3.5) |
| Device removal | New AK version; every host re-keys the encrypted chats it hosts; history stays under the old keys (§3.6) |
| Recovery | Argon2id (m = 64 MiB, t = 3, p = 1) → an X25519 recovery key pair; the AK is sealed to its public half, so rotations need no passphrase (§3.7) |
| AEAD | ChaCha20-Poly1305 (IETF, 96-bit random nonce), one versioned 28-byte header for every encrypted object (§4) |
| Rooms | Same chat id; the ciphertext lives in a new room `e2e1/{chatId}`; `chat2/{chatId}` becomes a tiny read-only **stub** that shipped clients show as a placeholder (§5) |
| Registry | Table-driven sealed fields: `<field>Sealed` holds the ciphertext, `<field>` holds a stand-in that shipped decoders accept or that hides the row from them (§6) |
| Push | Scheme A semantic alerts (event/source kinds + optional plain `spaces.name` for project sessions only; never `bots.name`, titles, prompts, commands, goal text or output). `asking` stand-in keeps non-text `permission` and `tone` enums only. No Notification Service Extension (§7) |
| Default switch | Worker var `E2E_NEW_CHATS` (`off`/`manual`/`auto`) gates rollout; the account's actual default is a **signed policy record** a device writes once every active device is ready (§3.10, §8) |
| Conversion | Host-run, resumable state machine: mint key → seed `e2e1` → switch → drain → stub (wipes the plaintext room, its R2 backup and tool-output blobs) (§9) |
| Memory stores | Treated like chats: a store becomes encrypted when an encrypted chat or workspace can write to it (§9.5) |
| Relay | Content of an encrypted chat crosses the device relay only inside a Noise session (§10.3) |

## 1. Threat model

**Protected against:** Cloudflare and the Edge operator, including a modified Worker, a
copy of Durable Object storage or R2, and a stolen WorkOS bearer token. They can't read
or undetectably alter the transcript, the sealed registry fields or the keys of an
encrypted chat.

**Not protected against, by design (O5):**

- The **host device**: it runs the chat, keeps the plaintext doc, the run journal, Pi
  sessions and worktrees on its disk. So does every device that opens the chat (local Loro
  docs and `docs.sqlite3`/`c2_<id>.loro` stay plaintext, protected only by FileVault / iOS
  Data Protection).
- **Model providers** and MCP servers: prompts and tool results go to them in plaintext.
- A **compromised member device**: it holds the keys until it is removed, and keeps what
  it already read.

**The Edge can still:** see metadata (§6.3); delay, drop, reorder or replay rows (Loro
merges make reordering and replay harmless; dropping is a denial of service); serve a
stale registry row or an older checkpoint (no freshness guarantee); withhold a newer key
version or trust chain (it can't forge or roll back either: both are signed and devices
fast-forward only); see what a shipped client sends into a stub room (§8.4).

**Not end-to-end even for an encrypted chat:** a networked workspace's questions to
another user's workspace travel through BotRoom as plaintext (§10.4), and relayed RPC on
a link that isn't a Noise session (§10.3 closes that for chat content only).

## 2. What exists today (facts this design relies on)

- **chat2 rooms are opaque relays** ([chat2 sync](chat2-sync.md)): rows are Loro updates
  (`rows(seq, device, batch_id UNIQUE, bytes)`), `seq` is assigned **by the server** at
  append (`apps/edge/src/chat/chat-log.ts` `appendRow`), the checkpoint and its frontier
  are client-written blobs, the frontier is a Loro version vector the client compares
  with its doc. Nothing on the Edge parses them. Encryption therefore needs no Edge logic
  beyond routing and a header check.
- **Registry rows are per-field LWW** ([Registry sync](registry-sync.md)): any field name
  matching `[a-zA-Z][a-zA-Z0-9]{0,63}`, ops ≤ 16 Ki UTF-16 units, bot records ≤ 14 Ki
  (`RECORD_MAX_BYTES`). Shipped decoders ignore unknown fields: Rust `RawChat` and friends
  have no `deny_unknown_fields` (`crates/doc/src/registry/rows.rs`); iOS reads chat fields
  from a dictionary and decodes records with `JSONDecoder`, dropping a row that doesn't
  decode (`apps/ios/Cypher/Sync/WorkspaceStore.swift` `project`, `changedRecords`).
- **Device trust** ([Device trust](device-trust.md), `crates/trust`): each installation has
  an Ed25519 identity key and an X25519 static key (Noise); the hash-chained group lives
  in the TrustRoom `t1/{userId}`; the Edge validates appends, devices verify and only
  fast-forward. The phone only joins: it never shows codes or approves devices. The
  identity key signs only prefixed bytes (`cypher-command-v1\0`, trust entries).
- **Notifications** ([Notifications](notifications.md)): alert copy uses Scheme A
  semantic event/source kinds plus optional plain `spaces.name` for project
  sessions only — never a chat title, workspace name (`bots.name`), prompt,
  command, goal text, routine/plan title or model output. The Worker reads only
  state and pure non-text enums: `status`, `asking.{requestId, askedAt,
  fromChatId, permission, tone}`, `subagents[].mode/status/updatedAt`,
  `lastMessageAt`, `lastSeenAt`, `archived`, `child`, `bot` markers,
  `spaces.name` and the bot records' `state`, `decision`, `direction`,
  `review`, `schedule.kind`, `topicChatId`, `lastRun.{at, endedAt, outcome}`.
  The host's session event (`crates/engine/src/auth.rs`
  `notification_event_body`) always strips free-text fields via
  `asking_stand_in` so `goal.objective`/`reason` and `askedBy` never leave the
  host.
- **Cloud delete** ([Deleting a chat's cloud data](cloud-delete.md)): the owner's
  RegistryRoom wipes a deleted chat's ChatRoom (`/internal/wipe`), its R2 backup
  `backup/chat2/{doId}/latest.json` and the `blob/{userId}/{chatId}/` prefix 24 h after
  the tombstone (`apps/edge/src/registry/chat-wipes.ts`, `apps/edge/src/chat/chat-wipe.ts`).
- **Tool outputs and attachments are not stored on the Edge** for current chats: hosts
  stopped uploading tool-output sidecars in `d94eef57` (2026-10-10, the route is
  read-only), and `PUT /attachments/*` is acknowledged and discarded
  (`apps/edge/src/legacy/attachments-route.ts`). Attachments go to the host over the
  device relay (`UploadChunk`/`UploadCommit`, `apps/ios/Cypher/Composer/Attachments.swift`)
  and are sealed into the doc's `sealedAttachments` map.
- **Workspace topics** ([Workspace chat in topics](workspace-segments.md)): each topic is
  a chat with its own room; `botSegments` (title, summary) and `botDecisions` (text, the
  owner's words) are registry rows written by the workspace's host; a plan's long text
  lives in the topic doc's `planBodies` ([plan body](plan-body.md)).
- **Memory stores** ([Memory](memory.md)) are Loro docs synced through chat2 rooms
  `chat2/mem-…`, with a `memoryStores` registry row (preview of `MEMORY.md`, held writes).
- **iPhones write no `devices` registry row.** Only engines do (`announce_device` in
  `crates/engine/src/host/workspace_host.rs`, with `version`, at boot). Every client sends
  a registry `hello{device, caps}`; iOS uses its trust device id there.

### 2.1 How shipped clients treat bytes they can't decode (desktop 0.4.10, iOS build 52)

Read at the tags `cypher-macos-v0.4.10-b1` and `cypher-ios-v0.4.0-b52`:

| Input | Desktop 0.4.10 (`crates/sync/src/chat_client/actor.rs`, `chat_frames.rs`) | iOS 52 (`ChatRoomClient.swift`, `SessionStore.swift`, `ChatFrames.swift`) |
|---|---|---|
| A row whose bytes aren't a Loro update | sink skips it, cursor advances | `applyRow`: "row import failed; skipping row", cursor advances |
| A checkpoint that doesn't import | "checkpoint import failed" → `SessionEnd::Reconnect` | `applyCheckpoint` false → "checkpoint not loaded; redialing" |
| A frontier that isn't a version vector | not contained → fetch the checkpoint | `VersionVector.decode` fails → not contained → fetch the checkpoint |
| Unknown field in the `state` header | ignored (`StateHeader` is plain serde) | ignored (`ChatStateHeader` reads known keys) |
| `error{code:"bad_push", batchId}` | batch retired from the queue, `PushRejected` (a compensating checkpoint only on the host) | batch retired from `pending` |
| Unknown registry field | ignored | ignored |
| A bot record missing a required field | row skipped | row dropped (`try?` decode) |

So ciphertext in the existing room would **not** be tolerated: both clients would redial
and download the whole (undecodable) checkpoint again after every backoff, up to every
30 s while the chat is open, and iOS 52's room ledger would re-upload its plaintext copy
of a converted chat (`RoomLedger` heal). This design never shows them ciphertext: they
keep dialling `chat2/{chatId}`, which for an encrypted chat holds a small plaintext stub
(§5.2) that both import like any doc.

## 3. Keys

### 3.1 Hierarchy

```mermaid
flowchart TD
  P["Recovery passphrase"] -->|Argon2id| R["Recovery X25519 key pair (derived, never stored)"]
  D1["Member device X25519 key (trust chain)"] -->|HPKE envelope| AK
  R -->|HPKE envelope| AK["Account key AK v(n)"]
  AK -->|ring: AK v(n-1) sealed under v(n)| AKo["AK v(n-1), v(n-2)…"]
  AK -->|ChaCha20-Poly1305 wrap| CK["Chat key CK (per chat, in chats row e2e)"]
  AK -->|wrap| WK["Workspace key WK (per workspace, in bots row e2e)"]
  AK -->|wrap| SK["Store key (per memory store)"]
  CK --> C["e2e1 rows, checkpoint, frontier; sealed chats/sessions fields"]
  WK --> W["sealed bot record fields"]
```

| Key | Size | Id | Made by | Stored on the Edge as |
|---|---|---|---|---|
| AK | 32 random bytes | `version` (u32, 1, 2, …; linear by compare-and-swap) | a full-control member holding the previous version (or none, for v1) | an AK record (commit, ring) + one HPKE envelope per recipient, in the TrustRoom |
| CK | 32 random bytes | 8 random bytes (`ckId`, hex in JSON) | the chat's host | `keys[]` of the chats row's `e2e` field, wrapped under an AK version |
| WK | 32 random bytes | 8 random bytes | the workspace's host | `keys[]` of the bots row's `e2e` field |
| Store key | 32 random bytes | 8 random bytes | the store's host | `keys[]` of the memoryStores row's `e2e` field |
| Recovery key pair | X25519 | the recovery record's `rev` | derived from the passphrase | its public key in the recovery record; an envelope to it per AK version |

Why random per-chat keys wrapped by the AK rather than keys derived from the AK: a chat can
be re-keyed by its host without touching any other chat (§3.6), and a single chat's key can
later be given to someone without giving them the account (no such feature is planned; the
cost is ~120 bytes per chat row).

AK records are per **user** (the TrustRoom is `t1/{userId}`), so one AK covers the user's
chats in every organization.

### 3.2 The AK record and the key ring

```json
{
  "v": 1,
  "version": 2,
  "commit": "<hex 32: SHA-256(\"cypher-e2e-ak-commit-v1\\0\" ‖ u32be(version) ‖ AK)>",
  "chainSeq": 17,
  "prev": "<base64url 60 bytes: AK v1 wrapped under AK v2, §4.5; absent for version 1>",
  "by": "<device id of the minting member>",
  "at": 1764400000000,
  "sig": "<hex 64: Ed25519 by `by`'s identity key over the signing bytes>"
}
```

Signing bytes: `"cypher-e2e-key-v1\0" ‖ u32be(version) ‖ commit ‖ u64be(chainSeq) ‖
lp(prev bytes) ‖ lp(by) ‖ u64be(at)`, where `lp(x) = u32be(len) ‖ x` (the trust
encoding, `crates/trust/src/encoding.rs`).

- `chainSeq` is the length of the minting device's verified trust chain. A reader accepts
  a record only if `by` is a full-control member at that chain position.
- `commit` lets a reader check that an envelope opened to the key the record names (a
  wrong key is refused instead of silently encrypting new chats under it).
- `prev` makes a ring: holding AK v(n) gives every earlier version, so a new device needs
  one envelope, and old chats are never re-wrapped.

### 3.3 Envelopes

One per (AK version, recipient). The recipient is a device id or `recovery`.

```json
{
  "v": 1,
  "version": 2,
  "to": "ios-3fa94c21",
  "toKey": "<hex 32: the recipient's X25519 public key the envelope was sealed to>",
  "enc": "<hex 32: HPKE encapsulated key>",
  "ct": "<base64url 48 bytes: HPKE ciphertext of AK>",
  "by": "<writer device id>",
  "at": 1764400000000,
  "sig": "<hex 64>"
}
```

- **HPKE** (RFC 9180) base mode, KEM `0x0020` DHKEM(X25519, HKDF-SHA256), KDF `0x0001`
  HKDF-SHA256, AEAD `0x0003` ChaCha20-Poly1305. `info = "cypher-e2e-ak-v1\0" ‖
  u32be(version) ‖ lp(to) ‖ toKey`, `aad = commit`, plaintext = AK.
  iOS: CryptoKit `HPKE.Sender` / `HPKE.Recipient` with `.Curve25519_SHA256_ChachaPoly`
  (iOS 17+; the app targets iOS 26). Rust: the `hpke` crate (new dependency, RustCrypto
  primitives underneath). A standard construction with test vectors on both sides beats a
  hand-made ECIES of the same primitives.
- **The recipient key is the device's existing X25519 key from the chain** (`dhPub`), the
  one Noise uses. That is what lets a member that has not updated yet receive the key:
  its envelope waits in the TrustRoom and opens once it updates. Reusing a static X25519
  key across Noise IK and HPKE is safe here: HPKE's key schedule binds its own suite id,
  `info` and the ephemeral key, and no output of one protocol is ever an input of the other.
- Signing bytes: `"cypher-e2e-env-v1\0" ‖ u32be(version) ‖ lp(to) ‖ toKey ‖ enc ‖ ct ‖
  lp(by) ‖ u64be(at)`. A reader accepts an envelope whose writer was a full-control member
  at or after the version's `chainSeq` (it may have been removed later; its envelope for an
  older version stays valid). HPKE alone authenticates nothing about the sender: without
  the signature the Edge could seal a key of its own to every device.
- The device-trust rule "the identity key only signs bytes with a known prefix" gains the
  four prefixes of this document (`cypher-e2e-key-v1`, `-env-v1`, `-rec-v1`, `-pol-v1`).

### 3.4 Chat, workspace and store keys

The `e2e` field on a `chats`, `bots` or `memoryStores` row:

```json
{
  "v": 1,
  "state": "on",
  "keys": [
    { "id": "8c1f0a77d2e94b30", "ak": 2, "wrap": "<base64url 60 bytes>" }
  ],
  "since": 1764400000000
}
```

- `v: 1` names the room generation: content in `e2e1/{id}` (§5.1). `state` is `on` or
  `converting` (§9). `since` is when the row became encrypted.
- `keys` is **append-only**; the last entry is the one to write with. `wrap` is the key
  sealed under AK `ak` (§4.5). Readers union the list with every key they have seen for
  that row (kept locally), so a stale row served by the Edge can't take a key away or roll
  writers back to a key a removed device knows.
- **One writer:** the row's host (`chats.deviceId`, `bots.hostDeviceId`,
  `memoryStores.hostDeviceId`), like every host field. A key is minted only by the host,
  only when the row has none or during a re-key (§3.6), never twice concurrently. A host
  change (session migration) hands the field over; migration to a device that can't read
  encrypted chats is refused (§10.2).
- A chat inherits encryption from where it comes from: subagent children, forks, side chats
  and their promotion, a workspace's topics, threads, close passes and memory passes of an
  encrypted chat or workspace are created encrypted, each with its own CK.

### 3.5 Who gets the AK: pairing is the approval

- A **full-control member** gets an envelope automatically: any full-control member that
  holds the AK and sees, in its own verified chain, a full-control member without an
  envelope for the newest version writes one. The device that approved the pairing does so
  right after appending the `add` entry, so a newly paired iPhone can read encrypted chats
  within seconds. The Edge can't add a member (the chain is signed and verified on every
  device), so this needs no second prompt.
- The iPhone never approves pairings, but it may write envelopes for members it verifies:
  it is a key holder like any other full-control member.
- A **receive-only member** ("machines you don't fully trust — a shared server, a CI box")
  gets no envelope until the owner allows it. Key-holding desktops show it as a Needs you
  item and in Settings → Devices ("‹name› can't read encrypted chats. Allow?"). Allowing
  writes its envelope; the envelope's existence is the allowance, so rotations re-seal to
  it (§3.6). Until allowed, that device hosts only plaintext chats (§10.2).
- Making a member receive-only later does not take back a key it has; Settings says so and
  offers **Rotate keys** (§3.6).

### 3.6 Device removal and rotation

When a member's verified chain contains a `remove` entry newer than the newest AK record's
`chainSeq`, any full-control key holder mints AK v(n+1) by compare-and-swap
(`POST /trust/e2e/keys` with `expect: n`; the loser of a race reads the winner and uses
it). The new version's recipients are exactly the previous version's recipients that are
still members, plus `recovery` (sealed to the recovery public key: no passphrase needed).
**Rotate keys** in Settings does the same by hand.

Then each host **re-keys** what it hosts: for every encrypted chat, workspace and store row
it is the host of, it appends a new key wrapped under AK v(n+1) to `keys` (one registry
update per row, batched under the op cap). Writers switch to the newest key as soon as
they see it; the host's next checkpoint re-encrypts the whole doc under it.

- Old chats are **not re-wrapped**: the ring gives old AK versions, so nothing has to be
  rewritten for new devices to read them.
- What the removed device keeps: everything it could already read, including the old CKs.
  What it loses: every row written under the new keys, so new messages in old chats too.
  If it still has a valid WorkOS session it can still download ciphertext; it can't open
  it. Settings tells the owner to also sign that device out.
- History is not re-encrypted (it would be a full conversion of every chat for content the
  removed device already had).

### 3.7 Recovery passphrase

**KDF: Argon2id**, RFC 9106. Memory-hard against the GPU/ASIC guessing that a copy of the
recovery record invites. scrypt is also memory-hard, but Argon2id is the RFC's and OWASP's
first choice and the Rust `argon2` crate (RustCrypto, pure Rust, same family as the
`chacha20poly1305` and `hkdf` crates already in `Cargo.lock`) is one small dependency.
PBKDF2 (the only KDF in CommonCrypto) was rejected: not memory-hard.

**iOS implementation: the reference C implementation, vendored.** CryptoKit has no Argon2 or
scrypt. The authors' reference code (phc-winner-argon2, CC0/Apache-2.0: `argon2.c`,
`core.c`, `ref.c`, `blake2/blake2b.c`, about 1.5k lines, no SIMD) goes to
`apps/ios/Cypher/Vendor/Argon2/` behind a bridging header, wrapped by
`apps/ios/Cypher/Sync/E2ERecovery.swift`. It is the implementation most bindings are
built on and is pinned by the RFC's test vectors plus vectors generated by the Rust crate.
A hand-written Swift port would be a new, unreviewed implementation of a primitive; a
libsodium package would bring a large API surface for one function.

**Parameters:** m = 64 MiB (65 536 KiB), t = 3, p = 1, 16-byte random salt, 32-byte output
(RFC 9106's second recommended setting with one lane). Step 2 measures it on the oldest
iPhone iOS 26 supports; the target is ≤ 1.5 s, and t drops to 2 if it is slower. The
parameters are stored in the record, so a later change of passphrase can raise them.

**Derivation:** `seed = Argon2id(normalize(passphrase), salt, m, t, p, 32)`;
`recoveryPriv = HKDF-SHA256(ikm = seed, salt = "", info = "cypher-e2e-recovery-x25519-v1", 32)`
(X25519 clamps it). `normalize` = Unicode NFKC, trim, runs of whitespace to one space.
Minimum 12 characters (Unicode scalar values after normalising); **Suggest one** fills 20 Crockford base32 symbols (100 bits, the
pairing-code alphabet both sides already have).

**Record** (one per user, replaced by compare-and-swap on `rev`):

```json
{
  "v": 1,
  "rev": 2,
  "kdf": { "alg": "argon2id", "m": 65536, "t": 3, "p": 1, "salt": "<hex 16>" },
  "pub": "<hex 32: recovery X25519 public key>",
  "by": "<device id>",
  "at": 1764400000000,
  "sig": "<hex 64 over \"cypher-e2e-rec-v1\\0\" ‖ u32be(rev) ‖ lp(\"argon2id\") ‖ u32be(m) ‖ u32be(t) ‖ u32be(p) ‖ salt ‖ pub ‖ lp(by) ‖ u64be(at)>"
}
```

Because the AK is sealed to the recovery **public** key, rotations (§3.6) cover recovery
without anyone typing the passphrase, and no device stores anything that opens it: the
private half exists only while the owner types the passphrase.

Flows:

- **Set up** (Settings → Encryption → Turn on encryption): the owner sets the passphrase;
  the device mints AK v1 if none exists (`expect: 0`), writes envelopes for every
  full-control member and for `recovery`, then the recovery record. Required before the
  first encrypted chat (§15 Q2).
- **Change**: a key holder writes a new record (new salt, new key pair, `rev + 1`) and an
  envelope to the new public key for the newest AK version; older recovery envelopes are
  deleted. The old passphrase isn't needed: holding the AK is the authority.
- **Use on a new device** (no other device available, or none online): Settings →
  Encryption → "Unlock with recovery passphrase". The device fetches the record, verifies
  its signature against the chain, runs Argon2id, opens the newest `recovery` envelope and
  walks the ring. It now holds the AK; if it is a chain member it writes its own envelope,
  so the passphrase is needed once.
- **Every device lost**: the trust chain still lists the lost devices, and device trust has
  no way to join a group with no member left to approve. The recovered device holds the AK
  **outside** the group: it reads and writes encrypted chats through their rooms, hosts
  chats, and opens new AK versions with the passphrase again after a rotation. It can't
  receive envelopes or approve devices. Re-founding the group with a recovery-signed record
  is a device-trust change left for later (§15 Q11).

Offline guessing is the risk the record carries: anyone with the TrustRoom's storage can
try passphrases at Argon2id's cost. A 100-bit suggested phrase is out of reach; a short
human one is not. Settings says this in one line.

### 3.8 Storage on devices

| | AK ring (all versions) | Recovery private key | CKs, WKs |
|---|---|---|---|
| Desktop / Linux | one `cypher-secrets` secret `{device_root}/e2e-keys.json` next to `device-keys.json` (login Keychain on Apple-signed macOS, 0600 file otherwise) | never stored | unwrapped from registry rows on use, cached in memory |
| iOS | Keychain, `e2eKeys`, this device only, after first unlock (like `deviceTrustKeys`) | never stored | in memory |

A device that signs out deletes its AK ring, as it deletes its trust chain copy.

### 3.9 TrustRoom records and routes

New SQLite tables in `apps/edge/src/trust/trust-room.ts`:

| Table | Key | Body |
|---|---|---|
| `e2e_keys` | `version` | AK record (§3.2) |
| `e2e_envelopes` | `(version, recipient, to_key)` | envelope (§3.3); a re-paired device id with fresh keys gets its own row |
| `e2e_recovery` | singleton | recovery record (§3.7) |
| `e2e_policy` | singleton | policy record (§3.10) |

Routes (owner-auth, `/trust/*` → `t1/{userId}`, `apps/edge/src/trust/trust-route.ts`):

| Route | Body | Answer |
|---|---|---|
| `GET /trust/e2e` | — | `{head, keys, envelopes, recovery, policy, newChats}`; `newChats` is the Worker var `E2E_NEW_CHATS` |
| `POST /trust/e2e/keys` | `{expect, key, envelopes}` | `{head}`; 409 `{head}` when `expect` isn't the head |
| `PUT /trust/e2e/envelopes` | `{envelopes}` | `{ok}`; existing rows are kept (insert-or-ignore) |
| `PUT /trust/e2e/recovery` | `{expectRev, recovery, envelopes}` | `{rev}`; 409 on a stale `expectRev`; deletes older `recovery` envelopes |
| `PUT /trust/e2e/policy` | `{expectRev, policy}` | `{rev}`; 409 on a stale `expectRev` |

The Edge validates shape and sizes and verifies each signature against its copy of the
chain (Web Crypto Ed25519, as `trust-chain.ts` already does), so a stolen bearer can't fill
the tables with junk. Devices still verify everything themselves. `GET /trust/chain`
answers gain `e2eHead: {keys, recoveryRev, policyRev}` and the TrustRoom's chain-head hint
to subscribed RegistryRooms carries it too, so devices fetch `/trust/e2e` only when
something changed.

### 3.10 The account's default: a signed policy record

```json
{ "v": 1, "rev": 3, "newChats": "encrypted", "since": 1764400000000, "by": "<device id>", "at": 1764400000000, "sig": "<hex 64>" }
```

Signing bytes: `"cypher-e2e-pol-v1\0" ‖ u32be(rev) ‖ lp(newChats) ‖ u64be(since) ‖ lp(by) ‖
u64be(at)`. `newChats` is `encrypted` or `plain`.

- The Worker var `E2E_NEW_CHATS` decides only what the clients **offer** (rollout, §8.1).
  What new chats actually are is the policy record, which the Edge can't forge. Once a
  device has seen `encrypted` it keeps it (sticky, the higher `rev` wins), so a Worker that
  hides the record or flips the var can't quietly make new chats plaintext.
- It is written by a full-control desktop when the readiness rule (§8.2) first holds under
  `auto`, or by the owner in Settings → Encryption → "Encrypt new chats" at any time
  (O2's "by hand"). The owner can switch it back to `plain` the same way (§15 Q8).
- **Downgrade check.** A device that knows `encrypted since T` treats a chat created after
  T without an `e2e` field as suspect: it shows it, but doesn't push to its room and says
  "This chat's encryption couldn't be confirmed" until the chat's host, asked over a Noise
  session (`GetChatEncryption`), confirms it is plaintext. A device also remembers every chat it has seen encrypted. The remaining gap: a
  device that has never fetched the policy and never seen the chat can be shown a fake
  plaintext row for a new chat, and what the owner types there reaches the Edge. The host
  never writes into such a room, so the chat itself stays encrypted.

## 4. Formats

### 4.1 AEAD and nonces

**ChaCha20-Poly1305 (RFC 8439)** everywhere:

- Both sides have it without new code: CryptoKit `ChaChaPoly`, Rust `chacha20poly1305`
  (already in `Cargo.lock`). Noise already uses it, so device trust and E2E
  share one AEAD.
- Constant-time in software, fast on Linux ARM boards without AES instructions; AES-256-GCM
  would be as fast on Apple silicon but not everywhere headless engines run.

**Nonces: 96 bits from the OS CSPRNG** (`getrandom`; CryptoKit `ChaChaPoly.Nonce()`), one
per seal, never derived from counters (several devices write under one key with no shared
counter). With random nonces a key stays safe for 2³² messages (collision chance 2⁻³²).
Even a chat that streams one row every 120 ms for 10 hours a day for a year seals
1.1 × 10⁸ ≈ 2²⁷ rows (collision chance about 2⁻⁴³), and any re-key (§3.6) starts a fresh
budget. A host that has sealed 2³⁰ rows under one CK (counted locally) re-keys the chat.

### 4.2 The envelope

Every encrypted object on the Edge (rows, checkpoints, frontiers, sealed registry fields)
is one envelope:

| Offset | Bytes | Field |
|---|---|---|
| 0 | 4 | magic `43 59 45 31` ("CYE1") |
| 4 | 1 | format version, `01` |
| 5 | 1 | kind: `01` row, `02` checkpoint, `03` frontier, `04` registry field; `05` blob, `06` attachment, `07` presence are reserved |
| 6 | 1 | algorithm: `01` = ChaCha20-Poly1305 |
| 7 | 1 | flags, `00` (anything else: refuse) |
| 8 | 8 | key id (the CK / WK / store key id) |
| 16 | 12 | nonce |
| 28 | n + 16 | ciphertext ‖ Poly1305 tag |

Overhead: 44 bytes. A reader refuses, without trying to decrypt: a wrong magic ("not an
envelope", e.g. a plaintext Loro update), an unknown version, kind, algorithm or flag, a
kind other than the one its context expects, an unknown key id (after one key refresh), or
fewer than 44 bytes.

### 4.3 Associated data

`AAD = "cypher-e2e-v1\0" ‖ header (bytes 0–27) ‖ binding(kind)`, with `lp` as in §3.2.
The reader builds the binding from what it knows independently of the payload:

| Kind | Binding | Where the reader gets it |
|---|---|---|
| row | `lp(chatId) ‖ lp(room) ‖ lp(batchId) ‖ lp(device)` | the room it dialled; the `row` frame's `batchId` and `device` |
| checkpoint | `lp(chatId) ‖ lp(room) ‖ u64be(seqCovered)` | the `state` frame's `checkpointSeq` (and the seq the checkpoint response is stamped with) |
| frontier | same as checkpoint | the `state` frame |
| field | `lp(rowKind) ‖ lp(rowId) ‖ lp(fieldName)` | the registry row and the plain field the sealed one stands for |

`room` is the room name prefix, `e2e1`. What the binding stops: moving a row to another
chat or room, renaming its batch or device (so the Edge can't make a row look like one
another device wrote or dodge batch dedupe), passing a checkpoint off as covering another
seq, and swapping sealed fields between rows or fields.

Not bound, on purpose:

- **The row's `seq`**: the server assigns it after the client sealed the row, so it can't
  be known at sealing time. `batchId` is the client's unique name for the row instead;
  Loro import order doesn't matter.
- **The user id**: keys are per user, so another user's ciphertext already fails to open.
  Binding the WorkOS id would make an identity migration (as the `d2/` device rooms once
  needed) destroy every encrypted chat.

### 4.4 Rows, checkpoints, frontiers

- **Row**: plaintext = the Loro update bytes the client would push today. Sealed when the
  frame is built, so the durable outbox (`chat_outbox`) and the iOS queue keep plaintext
  updates and stay room-agnostic (a conversion can move them, §9). A retry may seal the same
  batch again with a new nonce; the room keeps the first copy (`batch_id UNIQUE`). Applies
  to WS `push`, `POST /rows?device=&batchId=` and rows read back by `GET /rows` and HTTPS
  pulls (`ChatRoomClient.pullSync`, `TopicDocCache`).
- **Checkpoint**: plaintext = `checkpointId (16 random bytes) ‖ u32be(len(frontier)) ‖
  frontier ‖ snapshot`. **Frontier** (the `x-chat2-frontier` header and the `state`
  payload): plaintext = `checkpointId ‖ frontier`. A reader decrypts the frontier from
  `state` for the "already included?" test; after downloading the checkpoint it checks
  that both carry the same `checkpointId` and frontier, and otherwise treats the pair as
  torn (as it treats a checkpoint replaced mid-download) and dials again. Range-resumed
  downloads resume over ciphertext bytes; decryption runs once the body is complete. One
  envelope per checkpoint: a multi-megabyte ChaCha20-Poly1305 open takes about 10 ms on a
  phone, and Loro needs the whole snapshot in memory anyway.
- Encrypted frontiers also hide Loro peer ids and op counters from the Edge.

### 4.5 Key wraps

`wrap = nonce (12) ‖ ChaCha20-Poly1305(key = AK v, nonce, plaintext = 32-byte key, aad)`,
60 bytes, base64url without padding in JSON.

| Wrap | AAD |
|---|---|
| CK / WK / store key in a row's `e2e.keys[]` | `"cypher-e2e-ck-v1\0" ‖ lp(rowKind) ‖ lp(rowId) ‖ keyId (8) ‖ u32be(ak)` |
| ring: AK v(n−1) in AK v(n)'s `prev` | `"cypher-e2e-ring-v1\0" ‖ u32be(n)` |

### 4.6 Sealed registry fields

A sealed field's value is the string `"e2e1:" ‖ base64url-nopad(envelope)`, kind `04`,
under the row's key (§6.1). Its plaintext is the UTF-8 JSON of the value the plain field
would hold (a string, object or array alike). The `e2e1:` prefix lets a reader tell a
sealed value from anything else and names the format.

### 4.7 Tool outputs, attachments, previews, presence

- **Tool outputs**: nothing is uploaded for any chat since `d94eef57`; full outputs stay in
  the host's run journal and are read over the device relay. Encrypted chats keep it that
  way. A conversion deletes the chat's old `blob/{userId}/{chatId}/` objects (§9.3); their
  parts keep the summary the doc already holds. If uploads ever return, they use kind `05`
  with binding `lp(chatId) ‖ lp(partId)`.
- **Attachments** go to the host over the relay and never touch Edge storage; for an
  encrypted chat the relay must be a Noise session (§10.3). Kind `06` is reserved for an
  Edge-stored attachment, if one is ever added.
- **Stream previews** (`ephemeral-stream-v1`) are dormant: the Edge rejects them. If they
  are revived, an encrypted chat's preview frames carry kind `07` payloads.
- **Presence** frames in an `e2e1` room carry an empty payload or a kind `07` envelope; the
  room refuses anything else (no client sends presence content today).

### 4.8 Size limits

`MAX_ROW_BYTES` (1 MiB) applies to the envelope; writers split batches at
`1 MiB − 44`. Registry writers measure the op **after** sealing against the 16 Ki op cap
and the 14 Ki record cap: a sealed field costs `ceil(4(n + 44)/3) + 5` UTF-16 units plus its
stand-in, so the room a bot record has for its text drops from about 14 Ki to about 10 Ki.
The `subagents` projection's fitting (`crates/doc/src/registry.rs`) runs on the sealed
size.

## 5. Rooms: where an encrypted chat lives

### 5.1 `e2e1/{chatId}`

The encrypted content lives in the **same ChatRoom class** under a new name and route:

| Route | DO name | Sub-routes |
|---|---|---|
| `/e2e1/:chatId/…` (new entry in `apps/edge/src/room-routes.ts`) | `e2e1/{chatId}` | `ws`, `checkpoint` (GET/POST), `rows` (GET/POST), `stats`, `reset` |

The forwarded query adds `mode=e2e1`; the room stores `meta.mode = "e2e1"` on its first
claim and from then on refuses (`error{code:"bad_push", batchId}` on WS, 400 on HTTP) every
row, checkpoint or frontier that is not an envelope of the right kind (§4.2), every
presence payload that is neither empty nor kind `07`, and `tail`/`diff` sidecars. That is a
header check, no crypto. Everything else (owner claim, seq, checkpoints, quotas, nightly
backup, hibernation) is the chat2 protocol unchanged, so the clients' sync code is reused
with a sealing hook (§13, step 3).

### 5.2 The stub in `chat2/{chatId}`

Shipped clients dial `chat2/{chatId}` for every chat whatever the row says (M2 in
[chat2 sync](chat2-sync.md)). For an encrypted chat that room holds a **stub**: a plaintext
Loro doc with `meta.epoch = 2` and one complete `assistant` message with one text part:

> 加密聊天，更新 Cypher 后查看

`POST /chat2/:chatId/stub` (new owner-auth sub-route; body = stub snapshot, header
`x-chat2-frontier` = the frontier to advertise) does, inside `blockConcurrencyWhile`:

1. what `internalWipe` does (close sockets with 4410, delete rows, blobs and the alarm);
2. install the body as the checkpoint, with `checkpointSeq = seqFloor = headSeq =` the old
   `headSeq` (so no client sees `headSeq < cursor` and runs its re-seed path);
3. set `meta.mode = "stub"`, keep `meta.owner`;
4. the Worker route then deletes the room's R2 backup (`backup/chat2/{doId}/latest.json`)
   and the `blob/{userId}/{chatId}/` prefix with `deleteChatR2`.

A stub room answers `hello` normally, with `stub: "e2e1"` added to the `state` header (both
shipped decoders ignore it, §2.1). It refuses every push with `error{code:"bad_push",
batchId}` (the code both shipped clients retire a batch on, §2.1), `POST /rows` with 409
`{error:"stub"}`, `POST /checkpoint`, `PUT tail/diff` and `reset` with 409. Posting the stub
again replaces it (idempotent). Only deleting the chat removes it (§5.5).

The host builds the stub with a fixed Loro peer id and the chat's creation time. For a new
chat the advertised frontier is the stub's own version vector. For a **converted** chat it
is the old doc's version vector at conversion merged with the stub's: a shipped iPhone
holding the old plaintext copy then believes the room has everything it has, and its room
ledger sends nothing up again (§8.4).

**When the host posts it:** right after creating an encrypted chat's row, before the first
`e2e1` push (a pending flag in the host's store retries it while offline), and as the last
step of a conversion (§9.3). For every encrypted chat, hidden threads included: one HTTP
request per chat, and no room for a shipped client to write plaintext into.

### 5.3 Which room a current client dials

| Chat row | Room | Notes |
|---|---|---|
| no `e2e` | `chat2/{id}` | as today |
| `e2e.state = "converting"` | `chat2/{id}` | the host is seeding `e2e1`; writes still go to chat2 |
| `e2e.state = "on"` | `e2e1/{id}` | content sealed with the newest key |
| no `e2e` yet (registry not synced) but `state.stub` arrives on `chat2/{id}` | switch to `e2e1/{id}` without importing the stub | covers a cold start that dials before the registry arrives |

The cursor belongs to the room: the Rust store's `snapshots` and `chat_outbox` gain a `room`
column (`crates/sync/src/store.rs`, next migration), and iOS's `c2_<id>.loro` records the
room its cursor and ledger belong to (`DocDisk.swift`, `RoomLedger.swift`). A cursor or
ledger from another room reads as 0 / empty. The doc itself is kept: a converted chat keeps
its Loro history (§9.1).

### 5.4 Cloud delete covers both rooms

`chat_wipes` (`apps/edge/src/registry/chat-wipes.ts`) wipes `chat2/{id}` **and**
`e2e1/{id}`, and `deleteChatR2` deletes both rooms' backups (two DO ids). The orphan sweep
(`apps/edge/src/ops/`) enumerates both names. `chatRoomName` in
`apps/edge/src/chat/chat-wipe.ts` becomes `chatRoomNames(chatId) → ["chat2/…", "e2e1/…"]`.

## 6. Metadata: registry rows

### 6.1 Sealed fields

One table, `SEALED_FIELDS`, in the crypto core (Rust `crates/e2e/src/fields.rs`, Swift
`apps/ios/Cypher/Sync/E2EFields.swift`, pinned by `protocol/vectors/e2e-rows-v1.json`).
For a row whose key resolves (the row's own `e2e`, or the chat or workspace it belongs to),
each listed field `f` is written as `fSealed` (the ciphertext) plus `f` (a stand-in); every
other field stays plaintext. The rule is generic: a field holds the owner's or an agent's
free text, or text derived from a chat → sealed; ids, states, times, counts, enums →
plaintext. Step 2 adds a completeness test: every `String`/`Option<String>` field of every
row struct (and every nested one) must be listed as sealed or as plain, so a new field
fails CI until someone classifies it.

| Kind (key) | Sealed fields → stand-in |
|---|---|
| `chats` (its CK) | `title` → `"加密聊天"`; `lastMessagePreview` → `"加密聊天，更新 Cypher 后查看"`; `child` → keep `parentChatId, parentRunId, agent, mode, toolCallId`, `task: ""`, `profile: {systemPrompt: ""}` (required: without it a shipped decoder drops the whole chat row) |
| `sessions` (CK of `chatId`) | `subagents` → keep `runId, toolCallId, agent, mode, status, startedAt, updatedAt, endedAt, childChatId`, `task: ""`, no `progress`; `progress`, `notice`, `recovery` → `null`; `asking` → keep `requestId, askedAt, fromChatId, permission, tone` (`askedBy` and `goal` stay strictly sealed) |
| `bots` (its WK) | `name` → `"加密工作区"`; `instructions` → `null` |
| `botWork` (WK) | `title`, `instruction`, `summary`, `steps`, `result`, `steered`, `levelQuote` → omitted; `decision` → keep its kind and time |
| `botApprovals` (WK) | `action`, `reason` → omitted; `decision` → keep its kind and time |
| `botExchanges` (WK) | `question`, `answer` → omitted; `review` → keep its kind and time |
| `botNotes` (WK) | `text` → omitted; `source` → keep `kind, chatId` (a bot note's source carries the chat's title) |
| `botActivity` (WK) | `text` → omitted |
| `botRoutines` (WK) | `name`, `prompt`, `runNote` → omitted; `lastRun` → keep `at, endedAt, outcome, chatId, manual` (its `summary` goes) |
| `botShortcuts` (WK) | label and request text → omitted |
| `botSegments` (WK) | `title`, `summary` → `null` (`pass` holds only `chatId, at, attempts`: plain) |
| `botDecisions` (WK) | `text`, `words` → omitted; `edit` → keep `at` |
| `memoryStores` (its store key, once the store is encrypted, §9.5) | `preview` → `""`; `held`, `decided` → `[]`; `lastPass` → keep everything but `summary` |
| `devices`, `spaces`, `botConnections`, `botInvites`, `customCommands` | nothing sealed: ids, names of devices, projects and the peer's workspace, and custom commands, which are account-wide with no chat or workspace key (§6.3) |

Stand-in kinds, and why:

- **Placeholder string** where a shipped client shows the field (chat titles and previews,
  workspace names): they show the placeholder.
- **Omitted** for a leaf record's required text: shipped decoders then drop the row
  (§2.1), so an old phone can't show or blindly approve a plan it can't read. The Worker's
  Needs you rule reads only `state`, `decision`, `direction` and `review`, which stay.
- **Kept projection** for objects the Worker or a shipped decoder needs structurally
  (`subagents`, `asking`, `child`, `decision`): ids, kinds and times stay, text goes.
- **Parent rows stay decodable** (`chats`, `bots`): a shipped engine that couldn't decode a
  workspace's `bots` row could take the workspace for deleted and sweep its records.

Readers unseal in one place, before decoding: `RegistryDoc`'s readers
(`crates/doc/src/registry.rs`, `read_chats`, `read_records`, …) and iOS
`WorkspaceStore.project` / `changedRecords`. So every consumer sees the same typed values
as today and nothing else changes. Writers seal in one place: the op builder of
`RegistryDoc` and iOS's registry writes (`WorkspaceStore+Bots.swift`, `updateChat`).

### 6.2 Writes from shipped clients

A shipped client can still write a plain field of an encrypted row: a rename on desktop
0.4.10 writes `title` in plaintext (what the owner typed there reaches the Edge; nothing can
stop that). Rule for every sealed field: when the plain field's clock is newer than the
sealed field's and its value isn't the stand-in, current clients show the plain value, and
the row's writer (the host for host fields, any key holder for owner fields like `title`)
seals it: writes `fSealed` = seal(value) and `f` = stand-in in one op.

### 6.3 What the Edge still sees

- Accounts, organizations, device ids, device names and platforms (the trust chain and
  `devices` rows), engine versions, IP addresses, when every socket opens and closes.
- Chat ids and which chats are encrypted; parent/child links, workspace and thread markers
  (`bot.botId`, thread kind), `spaceId`, `cwd`, `branch`, `checkoutId`, harness and model
  config, `harnessSessionId`, `createdAt`, `lastMessageAt`, `lastSeenAt`, archived, pinned.
- Session status and its timing (runs start, end, fail, ask), subagent counts, modes and
  statuses, question request ids, times, and non-text permission/tone enums (`permission`,
  `tone`), whether a Needs you item exists and its kind, plan/approval/exchange states,
  routine schedules/outcomes, topic sequence numbers, sizes and message counts
  (`botSegments.entries`, `bytes`), decision counts.
- Every row's size, time and writing device (streaming cadence reveals roughly how long
  messages are and how fast tokens arrive), checkpoint sizes, row counts.
- Notification events, unread counts, badge numbers, push tokens, which phone is the target.
- Key metadata: how many AK versions and when they were minted, which devices hold an
  envelope, whether a recovery passphrase is set and its KDF parameters, the policy.
- Plaintext that shipped clients write into stubs (refused, but it arrives, §8.4) and their
  plain-field edits (§6.2).
- The cross-user bot network's questions and answers (§10.4).

## 7. Push notifications

**Phase 1 uses Scheme A** ([Notifications](notifications.md)): APNs alerts carry
crisp, closed-enum semantic titles and bodies derived from `eventKind` and
`sourceKind`, plus an optional sanitized `spaces.name` project name **for
project sessions only** (e.g. `cypher · High-risk approval needed`). Because
`spaces.name` is already plaintext (`KeyOf::None` in `SEALED_FIELDS`) and
everything sealed stays off the wire, an encrypted chat's alert is identical to
a plaintext chat's and never reveals private content or whether the chat is
encrypted.

Strict privacy boundary for Edge and APNs:

- **Never sent to Edge/APNs:** chat titles (`chats.title`), workspace names
  (`bots.name`, which is sealed — omitted on all workspace notices), prompts,
  tool commands/arguments, `SessionAsk.askedBy`, `SessionAsk.goal` (`objective`
  and `reason`), plan/routine titles or prompts, and model output.
- **Registry `sessions.asking` stand-in (§6.1):** keeps only pure IDs,
  timestamps and closed non-text enums — `["requestId", "askedAt",
  "fromChatId", "permission", "tone"]`. `askedBy` and `goal` stay strictly
  sealed; a blocked goal is identified solely by its `goal:` prefix in
  `requestId` with zero text leak.
- **Host notification event (`crates/engine/src/auth.rs` `notification_event_body`
  and `crates/engine/src/e2e.rs` `asking_stand_in`):** strips `asking` down to
  the exact same stand-in (`requestId`, `askedAt`, `fromChatId`, `permission`,
  `tone`; `asked_by: None`, `goal: None`) before sending over HTTP or WebSocket,
  so the Worker's `notify_kv` (`eventState:`) never stores `goal.objective`,
  `goal.reason` or `askedBy`.
- **Rich decrypted context** (chat titles, workspace names, command/question
  details, goal objective/reason, routine/plan titles) is rendered only locally
  on Desktop banners and iOS foreground in-app banners.

**Phase 2 (Notification Service Extension): still out of scope.** One could
decrypt sealed summaries on the lock screen later: a `mutable-content` alert, a
Keychain access group shared by the app and the extension holding the AK ring,
the chat's wrapped CK cached in an App Group container, and a host-sealed
summary in the payload (APNs allows 4 KB; the ~24 MB extension memory limit is
enough for HPKE and ChaCha20-Poly1305, and Argon2id never runs there). Phase 1
deliberately stays on Scheme A with no extension target, extra signing, or
lock-screen ciphertext decryption. Revisit if the owner asks for decrypted
previews on the lock screen (§15 Q14).

## 8. Rollout and shipped clients

### 8.1 Phases and the server switch

| Phase | Ships | `E2E_NEW_CHATS` | What works |
|---|---|---|---|
| R: read path | Edge (`e2e1` route, stub route, TrustRoom tables, hello caps), desktop 0.4.11 + engines, iOS build N | `off` | Everything needed to **take part** in an encrypted chat: hold keys, open envelopes, unlock with a passphrase, read and write `e2e1` rooms, unseal and seal fields, show the lock mark and the locked states. Settings → Encryption shows status and device readiness; no button creates encrypted chats yet. |
| W: write path | none (switch only) | `manual` | Turn on encryption (passphrase, AK v1), "Encrypt new chats" by hand, new encrypted chats, "Encrypt this chat", rotation, receive-only approval. |
| D: default | none | `auto` | A full-control desktop writes the policy record once readiness holds (§8.2). |

`off` again hides the write path's buttons; it never stops reading or writing chats that are
already encrypted, and never changes a policy record that says `encrypted` (§3.10). The
Edge deploys first (new routes only; old clients don't call them), then the engine and
desktop release, then the iOS build; the switch moves once those are installed on the
owner's devices. Runtime (`pi-runtime/`) is not part of any phase (§10.1).

### 8.2 The readiness rule

The brief's signal, the `devices` rows' `version`, misses iPhones: they write no `devices`
row (§2). So readiness comes from what every client sends anyway, the registry `hello`:

- Current clients send `caps: ["trust", "e2e1"]` (Rust `crates/sync/src/registry.rs`, iOS
  `RegistryClient.swift`); engines also write `caps` into their `devices` row next to
  `version`.
- The RegistryRoom records each hello's device id, time and caps in a new table
  `device_seen(device PK, at, caps)` (at most one write per device per hour) and adds
  `clients: [{device, at, caps}]` (devices seen in the last 90 days, at most 64) to the
  `state` it sends a hello that declared `e2e1`. Shipped clients get the `state` they get
  today.

A device is **active** if it said hello in the last 30 days. It **can read** if it declared
`e2e1`, is a chain member and holds an envelope for the newest AK version. Receive-only
members the owner hasn't allowed, and devices the owner removed, don't count. **Ready** =
`E2E_NEW_CHATS` is `auto`, an AK and a recovery record exist, and every active device can
read. Every device computes it from its chain, `/trust/e2e` and `state.clients` (step 2
pins the rule in `e2e-keys-v1.json`). The first full-control desktop that finds it true
writes `newChats: "encrypted"`.

Settings → Encryption lists what blocks it, one line per device: "iPhone ‹name› runs an
older Cypher (seen 3 days ago)", "‹desktop› isn't in your device group", "‹desktop› hasn't
received the key yet (offline since …)". A device id with no name in the chain or the
`devices` rows reads as "an iPhone" / "a device".

### 8.3 Why shipped clients see a placeholder and lose nothing

Proven from their decode paths (§2.1):

- **Registry**: an encrypted chat's row keeps `id`, `deviceId` and every plain field;
  `title` and `lastMessagePreview` are placeholders, `titleSealed`, `lastMessagePreviewSealed`
  and `e2e` are unknown fields both decoders ignore. The chat is listed as "加密聊天" with
  preview "加密聊天，更新 Cypher 后查看".
- **Room**: they dial `chat2/{chatId}`, the stub. Its `state` header is normal plus `stub`,
  which both ignore; its checkpoint is a normal Loro snapshot with one plain assistant
  message, which both import and show. No ciphertext ever reaches their Loro import, so no
  error, no redial loop.
- **Records**: an encrypted workspace's leaf records are missing required text and are
  dropped by both decoders; `bots` and `chats` rows stay decodable (§6.1).
- **Data loss**: none. Their local copies are untouched; the Edge holds the real content in
  `e2e1`, which they never dial; when they update, they switch rooms and their doc catches
  up (§5.3).

### 8.4 What shipped clients can still do, and what happens

| Action on a shipped client | Result |
|---|---|
| Open the chat | the placeholder message; on a device that had the chat before a conversion, its old local copy with the placeholder merged in (position not guaranteed: two unrelated Loro histories) |
| Send a message | the push is refused with `bad_push` and retired; the message stays grey in that device's copy and never runs. What was typed reached the Edge (refused, not stored). The placeholder already tells the owner to update |
| iOS 52 with the old copy of a converted chat | sends nothing again: the stub's frontier claims the old version vector (§5.2), so its room ledger finds nothing to heal |
| Rename, archive, pin, delete | rename: plain `title` written, sealed again by a current device (§6.2); archive, pin, delete: work (plain fields) |
| Approve a plan, answer a question | the plan isn't shown (record dropped); a question in a chat they can't read can't be answered (the panel's text lives in the doc) |
| Move the chat to itself (migration), fork it, open a side chat | migration and forks run on the host, which refuses an old target and forks encrypted; a side chat on an old desktop forks its copy of the stub |
| Host an encrypted chat | impossible: only current hosts create or convert them, and migration to an old device is refused (§10.2) |

## 9. Converting a chat

### 9.1 Same chat id, new room

The chat id stays; the room name changes from `chat2/{id}` to `e2e1/{id}`. The id is
referenced everywhere: `sessions` rows, `child.parentChatId`, bot thread markers,
`botWork.chatId`, plan bodies, notification targets and unread rows, `lastSeenAt` reads,
harness sessions, search indexes, signed commands (bound to their chat id) and launch
records, local docs, comments and links in other chats. A new id would have to rewrite all
of them, and shipped clients would show a duplicate chat. A new room name is invisible to
everything above the sync layer.

The **Loro history is kept**: the host seeds `e2e1` with its own doc's snapshot, so every
device's local copy stays valid (no duplicated messages, unlike the M3 rebuild) and only
cursors reset.

### 9.2 States

```mermaid
stateDiagram-v2
  [*] --> requested: owner writes encryptRequestedAt
  requested --> keyed: host mints CK, e2e.state = converting
  keyed --> seeded: host caught up on chat2, sealed checkpoint posted to e2e1
  seeded --> switched: e2e.state = on, fields sealed
  switched --> draining: chat2 stragglers forwarded into e2e1
  draining --> stubbed: POST /chat2/:id/stub (wipes rows, backup, blobs)
  stubbed --> done
  requested --> cancelled: owner cancels
  keyed --> cancelled
  seeded --> cancelled: e2e cleared, e2e1 reset
```

The host keeps one row per conversion in its store (`e2e_conversions(chat_id PK, state,
ck_id, seeded_version, switched_at, attempts, last_error, next_at)`, engine
`crates/engine/src/e2e/convert.rs`); the registry `e2e.state` is what other devices see. A
failed step retries after 1 min, 15 min, 1 h, then hourly; the error shows on the chat
("Encrypting… couldn't reach the server, retrying").

### 9.3 Steps (each idempotent)

1. **requested**: "Encrypt this chat" (any device) writes the owner field
   `encryptRequestedAt` on the chats row; it works offline and reaches the host whenever it
   syncs. Offered only when the host can read encrypted chats; when an active device can't
   (§8.2), the confirmation names it: "‹device› runs an older Cypher. It will show this chat
   as encrypted and keep its own old copy until it updates."
2. **keyed**: if the row has no `e2e`, the host mints a CK and writes
   `e2e = {v:1, state:"converting", keys:[ck]}`; if it has one, it reuses its keys.
3. **seeded**: once its chat2 client has joined and caught up, the host exports its
   snapshot at version V and posts it, sealed, as the `e2e1` checkpoint (`seqCovered` = the
   room's `headSeq`, 0 at first). Done already if the decrypted `e2e1` frontier includes V.
4. **switched**: the host writes `e2e.state = "on"`, `since = now`, and seals the row's
   text fields with their stand-ins in the same op, then rewrites the `sessions` row. Current
   clients see it and switch: they dial `e2e1`, compare the frontier, and push sealed
   whatever their doc holds beyond it (iOS through its room ledger; the Rust client exports
   the updates after the `e2e1` frontier once, on switching). Pending outbox batches move
   with them (§4.4).
5. **draining**: the host stays joined to `chat2` until no row has arrived there for
   10 minutes, and at least 10 minutes after the switch, at most 24 hours. Every op it
   imports from `chat2` after V is pushed, sealed, into `e2e1`. Current clients check the
   row before pushing to `chat2` and switch first, so stragglers are only those that hadn't
   seen the switch yet.
6. **stubbed**: `POST /chat2/:id/stub` with the stub and the frontier "V ∪ stub" (§5.2).
   This is the plaintext wipe: the room's rows, checkpoint and frontier, its R2 backup and
   the chat's tool-output blobs go, through the same `internalWipe` and `deleteChatR2`
   paths that cloud delete uses.
7. **done**: the local row is deleted. A second "Encrypt" on a done chat does nothing.

**Cancel** (offered until **switched**): the host clears `e2e` and `encryptRequestedAt` and
resets `e2e1/{id}` (`POST /e2e1/:id/reset`). After the switch there is no way back to
plaintext (§15 Q7).

**What stays plaintext on the Edge for a while:** nothing after step 6, except R2 objects
Cloudflare itself retains after deletion and registry backups from before the switch
(`backup/registry/{doId}/latest.json` is rewritten at the next nightly backup with the
sealed fields; older copies are not kept).

### 9.4 Workspaces and topics

"Encrypt this workspace" converts the workspace as a unit, on its host:

1. `bots.e2e` with a new WK, `state: "converting"`. From here every new topic, thread and
   close pass is created encrypted.
2. Every chat whose `bot` marker names the workspace converts as in §9.3, one at a time:
   closed topics first (sealed and immutable: the seed is the checkpoint at `seal.version`,
   so no draining is needed), then hidden threads, then the current topic last. A legacy
   doc cut into ranges (`<chatId>:<n>`) is one chat and converts once.
3. Every record of the workspace (`botWork`, `botApprovals`, `botExchanges`, `botActivity`,
   `botRoutines`, `botShortcuts`, `botSegments`, `botDecisions`) is rewritten with sealed
   fields and stand-ins, host and owner fields alike; a concurrent owner edit that wins over
   the reseal is sealed again by §6.2.
4. `bots.e2e.state = "on"`, `bots.name` sealed.

A new workspace created while the policy says `encrypted` starts encrypted.

### 9.5 Memory stores

A memory store is a chat2 room with a doc ([Memory](memory.md)), and memory passes write
into it what they learned from chats. So a store follows the same rules with its own store
key: once the policy says `encrypted`, new stores are created encrypted; and a store that an
encrypted chat or workspace is allowed to write to (`memory/access.rs` decides which) is
converted by its host before the first such write lands (stores are at most 512 KB, so
conversion takes seconds). Without this, facts from encrypted chats would go back to the
Edge in plaintext through `/you` and `/project` (§15 Q5).

**The store's archive** (`<store id>-archive`, where a reclaim moves cold notes,
docs/design/memory-reclaim.md) has no row of its own. A doc's encryption is read from the
row that owns it by the room-owner table (`cypher_proto::rooms::ROOM_OWNERS`,
`RegistryDoc::doc_owner`): the archive is in `e2e1` exactly when its store is, sealed under
the store row's keys, and its stub is the store host's to post. A store's conversion
converts the archive too: if the host holds it, it is seeded into `e2e1` before the store
switches, then drained and stubbed by a conversion of its own (`parent` =
`memoryStores/<store id>`). An archive left in `chat2` by an older version under a store
already encrypted gets the same conversion, seeded from the host's copy
(docs/development/sync-e2e-gaps.md).

## 10. Engine and agents

### 10.1 Plaintext stays on the host

Docs are plaintext in each device's local store; encryption happens only where bytes leave
for the Edge. So runs, `search_history` / `read_history` (`crates/engine/src/bots/history.rs`,
`bots/index.rs`, `bots/topics/search.rs`), memory passes (`memory/passes.rs`), topic
summaries and the close pass (`bots/topics/summary.rs`), the digest (`bots/topics/digest.rs`),
titles (`session/titles.rs`), context recovery and forks read local docs exactly as today.
The Pi runtime and the Claude driver run on the host and never talk to the Edge about chats;
they need no change.

Every path from the engine to the Edge, and what it carries for an encrypted chat:

| Path | Today | Encrypted chat |
|---|---|---|
| chat rows, checkpoints (`chat_client`, `host/doc_host/chat2_sync.rs`, `host/chat2_host.rs`) | Loro bytes | envelopes, `e2e1` room |
| registry rows (`RegistryDoc` writers: `host/workspace_host/entities.rs` previews, titles, bots records, topics, memory rows) | plaintext fields | sealed fields + stand-ins (§6.1) |
| notification event (`auth.rs`) | sanitized stand-in `asking` (`requestId, askedAt, fromChatId, permission, tone`) | sanitized stand-in `asking` (§7) |
| nudges (`POST /device/:id/nudge {chatId}`) | chat id | unchanged |
| device relay (Noise or plaintext link) | RPC frames | chat content only over Noise (§10.3) |
| BotRoom (cross-user network) | questions, answers | unchanged, not end-to-end (§10.4) |
| tool-output sidecars, attachments | none stored | none stored |

### 10.2 Hosts without the key

A host can create, run or convert an encrypted chat only if it holds the AK. Otherwise:

- new chats on it are created plaintext even when the policy says `encrypted`, and the
  new-session canvas says why ("‹host› can't read encrypted chats yet");
- a message to an encrypted chat whose host lost the key (signed out, keys deleted) is
  answered with the command outcome "‹host› can't read encrypted chats. Unlock it in
  Settings → Encryption.";
- session migration (`crates/engine/src/host/doc_host/migration.rs`) refuses a target that
  can't read encrypted chats, with that reason.

### 10.3 The relay carries chat content only over Noise

With "Only paired devices" off (the default), a relayed RPC from an unpaired client is
plaintext through the DeviceRoom. Encrypted chats require trust membership anyway (no
envelope without it), so the host refuses chat content of an encrypted chat on a plaintext
link: `MethodSpec` (`crates/rpc/src/lib.rs`) gains `chat_content: bool`, and the relay guard
(`crates/engine/src/rpc/relay.rs`) answers such a call with `e2e_requires_paired`. Methods
like `WatchDocMessages`, `FetchToolBlob`, `GetTopicDigest`, `SearchWorkspaceHistory`,
`UploadChunk`/`UploadCommit` and side-chat calls are marked; step 3 classifies every entry of
`SPECS` with a test that fails on an unclassified method. Files, terminals and git over a
plaintext link are not chats and stay as they are.

### 10.4 Networked workspaces

A question one of the owner's workspaces asks another user's workspace travels through
`BotRoom` (`bot1/…`) in plaintext, because the other user has no key; the answer comes back
the same way. Encrypting the workspace doesn't change that. The workspace's network
settings say "Questions to other people's workspaces aren't end-to-end encrypted" (§15 Q10).

## 11. Clients

Common to desktop (`crates/ui`) and iOS (`apps/ios`):

- **Encryption mark** (§15 Q15, decided 2026-12-05): a chat is marked only when its
  encryption differs from the account's default, which is the policy record this device
  has verified (§3.10; not the rollout switch, not whether this device holds the key).
  Under a plaintext default encrypted chats carry a small lock; under an encrypted default
  plaintext chats carry the open lock instead and encrypted ones nothing. A chat being
  converted or with a request pending counts as plaintext until it is `on`. Both glyphs in
  neutral ink (not the accent colour, not a warning colour); desktop the outline icons
  `lock` / `lock-open`, iOS the SF Symbols `lock.fill` / `lock.open`. Tooltips (iOS:
  accessibility labels) "End-to-end encrypted. Cloudflare and the Cypher server can't read
  this chat." / "Not end-to-end encrypted. Cloudflare and the Cypher server can read this
  chat." Where the mark shows:
  - desktop: the sidebar row (beside the pin; the glyph explains itself on hover), the tab
    (the tab's own tooltip explains), the workspace's tag in the sidebar header (its own
    chat's mark; its topics follow it; the picker's menu rows carry none), and the
    new-session canvas line for the chat it will create (below);
  - iOS: the Home rows, and the chat header and the workspace title by a header rule of
    their own (`EncryptionBadge.forHeader`): the header is the chat's own details, so it
    keeps the lock on **every** encrypted chat, under either default, and shows the open
    lock only where the chat differs from the default; a tap explains either. The desktop
    has no chat header; its tab shows only the listed mark, and the tab's tooltip carries
    the details instead ("… ‹host› and the model provider can." for every encrypted chat,
    the plaintext sentence only where the chat differs).

  Unmarked chats are explained by those details and by Settings → Encryption. **Not
  loaded → no mark**: until the device's encryption state is known (desktop: before
  `WatchEncryptionState`'s first frame, or never on an engine that doesn't serve it; iOS:
  while there is no key ring, e.g. signed out) nothing is marked, rather than a mark that
  may vanish a moment later. A device that holds no verified policy record (one outside
  the device group, which has no chain to verify it against) reads the default as
  plaintext, so it marks encrypted chats with the lock even where the account's default is
  encrypted. One rule, `cypher_proto::EncryptionBadge` (iOS `EncryptionBadge` in
  `apps/ios/Cypher/Session/EncryptionBadge.swift`), pinned by
  `protocol/vectors/encryption-marks-v1.json`; the no-key notice below is separate and
  shows under either default.
- **New chats**: follow the policy. The new-session canvas (desktop) and new session sheet
  (iOS) say something only where the chat will differ from the default:
  - encrypted default, the host can encrypt: nothing (no line, no switch);
  - encrypted default, the host can't (an older Cypher, or a host without the key; iOS also
    "This iPhone" while the phone waits for the key): the open lock and "Not encrypted.
    ‹host› can't read encrypted chats yet.", and the chat is created plaintext;
  - plaintext default with the write path on and a host that can encrypt: a switch for that
    chat. Desktop: "Not encrypted" while off, the lock and "End-to-end encrypted" once on.
    iOS: a standard toggle labelled with the lock and "Encrypted" (the label shows the
    mark the chat gets when on, whether on or off).

  There is no per-chat "off" switch under an encrypted default on either client (the
  desktop never had one; iOS dropped its own on 2026-12-05). A plaintext chat created after
  the policy's `since` is exactly what §3.10's downgrade check treats as suspect on every
  other device ("This chat's encryption couldn't be confirmed" until the host answers),
  so an opt-out would have made the owner's own choice look like an attack. Under an
  encrypted default a plaintext chat now arises only from a host that can't encrypt (above)
  or from before the default; to get one otherwise, the owner turns "Encrypt new chats"
  off.
- **"Encrypt this chat"** (chat menu) and "Encrypt this workspace" (workspace menu), with
  the confirmation of §9.3 and the progress "Encrypting… (step)" in the header.
- **Settings → Encryption** (desktop `crates/ui/src/settings/encryption.rs`; iOS Account ›
  Encryption): status (key held, version, recovery set), "Encrypt new chats" switch,
  readiness with one line per blocking device (§8.2), Set / Change recovery passphrase,
  Unlock with recovery passphrase, Rotate keys, "Encrypt existing chats…" (§15 Q13).
- **Settings → Devices**: each device's key status ("can read encrypted chats", "waiting
  for the key", "older Cypher", "receive-only: Allow reading encrypted chats").
- **Needs you** (desktop): a receive-only device without the key is an item, "‹device›
  can't read encrypted chats", with Allow and Not now, in every workspace's Needs you card;
  `cypher_proto::NeedsYou` gains `DeviceKey(device_id)`. No push. The phone doesn't show it
  (it never approves devices).
- **Error states**, each a quiet notice in the chat, never a blank transcript:

| State | Shown |
|---|---|
| no key on this device yet | "Encrypted. Waiting for one of your devices to share the key." + "Unlock with recovery passphrase" |
| key version this device can't open yet (rotation not reached it) | same, after one refresh of `/trust/e2e` |
| rows that fail authentication | skipped (cursor advances, like a malformed row today), logged `e2e: row failed authentication` with chat, batch and device; "Some messages couldn't be verified and aren't shown" |
| a sealed field that fails | the stand-in, logged |
| encryption state can't be confirmed (§3.10) | "This chat's encryption couldn't be confirmed"; sending disabled |
| conversion failing | "Encrypting… retrying (‹reason›)" |
| wrong recovery passphrase | "That passphrase doesn't open your keys." (no attempt limit: the work factor is the limit) |

- **Headless Linux**: `cypher e2e status`, `cypher e2e unlock` (passphrase on the
  terminal), `cypher e2e allow <device>` (`apps/cypher/src/e2e_cli.rs`).

## 12. Cost on Durable Objects and R2

Baseline from [DO cost](do-cost.md): about 36,300 billed requests a day (ChatRoom about
5,940), `billable = http + alarm + websocket messages / 20`; idle hibernated objects cost
only stored bytes.

**Requests**

| Event | Extra billed requests |
|---|---|
| a new encrypted chat | 1 (`POST /chat2/:id/stub`); the `e2e1` room replaces the chat2 room, so sockets, pushes and checkpoints are unchanged |
| a row, a checkpoint | 0 |
| key sync | 0 in steady state (fetched only when `e2eHead` changes); one `GET /trust/e2e` per device per key event (setup, rotation, new device) |
| registry hello | 0 (one SQLite write per device per hour, not a request) |
| converting one chat | about 2 HTTP (seed checkpoint, stub) + one `e2e1` upgrade per device that has it open + the drain socket kept ≤ 24 h, plus R2: 1 list (class A) and 1–2 deletes |
| rotation | registry ops for each encrypted row (batched, at 1/20 per frame), one `POST /trust/e2e/keys` |
| push notifications | 0 |

At about 150 chats created a day (sessions, subagents, threads, passes) that is about 150
billed a day, 0.4% of the baseline. Converting 1,000 existing chats is a one-off of about
3,000–5,000 billed requests.

**Bytes**

- Rows: +44 bytes each. Streamed text commits are the smallest rows (one every 120 ms,
  roughly 100–400 bytes), so +10–40% on those; ordinary rows of a few KB, +1–5%. The
  512 KB checkpoint threshold is reached a little sooner in streaming-heavy chats (at most
  ~10% more threshold checkpoints); the 200-row threshold is unchanged.
- Checkpoints and R2 backups: +44 bytes (+60 for the frontier) each, nothing measurable.
- Stub rooms: about 1–2 KB of DO storage per encrypted chat, never woken after creation
  except by shipped clients.
- Registry: about +300 bytes per encrypted chat row (the `e2e` field ~120 B, sealed title
  and preview ≈ 1.33 × plaintext + 64 B, stand-ins), and sealed records ≈ 1.33 × their text.
  10,000 encrypted chats ≈ +3 MB in the RegistryRoom and on every device.
- TrustRoom: about 400 bytes per envelope; a few devices × a few versions.

**CPU**: the Edge does no cryptography on content (a 28-byte header check); Ed25519
verification only on key, recovery and policy writes. Clients: ChaCha20-Poly1305 runs at
about 1 GB/s on a phone (10 ms for a 10 MB checkpoint); Argon2id about 1 s, only when a
passphrase is set or used.

## 13. Implementation map

### Step 2: crypto core (no wire changes)

- Rust crate **`crates/e2e`** (`cypher-e2e`, depends on `cypher-trust` for device records
  and identity signing): `envelope.rs` (§4.2–4.4 layout, AAD, seal/open, refusal reasons),
  `wrap.rs` (§4.5), `keys.rs` (AK records, ring, HPKE envelopes, signing bytes, verification
  against a `ChainState`), `recovery.rs` (Argon2id, normalisation, key pair, record),
  `policy.rs` (policy record, readiness rule §8.2), `fields.rs` (`SEALED_FIELDS`, stand-ins,
  the §6.2 rule, the completeness test over the proto structs), `tests/vectors.rs`
  (generator and check, like `crates/trust/tests/vectors.rs`). New dependencies: `hpke`,
  `argon2`.
- Swift under **`apps/ios/Cypher/Sync/`**: `E2EEnvelope.swift`, `E2EKeys.swift` (CryptoKit
  HPKE, ChaChaPoly, Curve25519.Signing), `E2ERecovery.swift` (Argon2 wrapper),
  `E2EFields.swift`, `E2EPolicy.swift`; vendored C in `apps/ios/Cypher/Vendor/Argon2/` with a
  bridging header for the app and test targets; `scripts/tests/e2e-vectors.swift` (standalone
  runner, macOS stage of `scripts/check.sh`, compiles the C with clang).
- TypeScript **`apps/edge/src/e2e/e2e-records.ts`**: envelope header check (§4.2), record
  shapes and signing bytes for the TrustRoom's validation.
- Vectors:
  - `protocol/vectors/e2e-keys-v1.json`: AK records (signing bytes, signatures), ring walks,
    HPKE envelopes **opened** (Rust seals with a fixed ephemeral key; CryptoKit can't take
    one, so Swift opens Rust's and round-trips its own), recovery (RFC 9106 vectors plus
    ours: passphrase → seed → key pair; normalisation cases incl. CJK and whitespace),
    policy records, readiness cases, refusals (wrong signer, receive-only signer, removed
    before `chainSeq`, commit mismatch, wrong passphrase).
  - `protocol/vectors/e2e-rows-v1.json`: one sealed vector per kind (key, nonce, binding
    inputs, plaintext → bytes, both directions); negatives: wrong key, tampered AAD (each
    binding input changed: chat id, room, batch id, device, seq, row kind, row id, field
    name), tampered header (kind, key id, flags), truncated, old/unknown header (version
    `02`, algorithm `02`, magic of a plaintext Loro update); CK wraps; the checkpoint/frontier
    `checkpointId` pairing; `registryFields`: the table and stand-in cases, including the
    legacy-write rule.
  - `protocol/README.md` gains the mirror row.

### Step 2 as built (2026-11-29)

What step 2 settled that the sections above left open, or changed:

- **Crate placement.** `cypher-e2e` sits in a new layer, "end-to-end keys", between
  foundation (`cypher-trust`, which it depends on) and model and transport, so
  `cypher-doc` and `cypher-sync` can use it in step 3 (`scripts/ci/check-crate-layers.py`,
  [Architecture](../architecture.md)). `cypher-trust` gained `E2E_DOMAINS`,
  `DeviceKeys::sign_e2e`, `DevicePublic::verify_e2e` and `DeviceKeys::dh_secret` (the
  four prefixes of §3.3; the secret opens envelopes).
- **Dependencies.** `hpke` 0.13 (not 0.15: 0.14+ moves to x25519-dalek 3, sha2 0.11 and
  hybrid-array, a second copy of every primitive) with only the X25519 KEM; `argon2`
  0.5.3 without `alloc` (which pulls `password-hash`; the caller allocates the blocks).
  Both build on crates already in `Cargo.lock`: the lock gains `hpke`, `argon2` and
  `cypher-e2e`, nothing else.
- **iOS.** CryptoKit HPKE (`.Curve25519_SHA256_ChachaPoly`) is available: it needs
  iOS 17 and the app targets iOS 26. The reference C sits in `apps/ios/Cypher/Vendor/Argon2/`
  (the app's file-system-synchronized group compiles it); the bridging header
  `Vendor/Argon2/Cypher-Bridging-Header.h` is set for the app and CypherTests, with
  `HEADER_SEARCH_PATHS` for its `<argon2.h>` include. Argon2id at the default
  parameters took 0.74 s in the iPhone 17 simulator on the Mac mini; t stays 3 until it
  is measured on the oldest supported phone (Q12).
- **Recovery and policy records carry no chain position**, so a removed member's keys
  could otherwise sign a new one (a recovery record with the attacker's public key would
  then receive every rotation). Rule: each is valid while its signer is a full-control
  member of the reader's chain; when the signer leaves full control, any full-control key
  holder signs the same content again with `rev + 1` (`RecoveryRecord::resign`,
  `PolicyRecord::resign`; no passphrase needed). AK records keep the `chainSeq` rule: a
  removed device can still mint a record that names an old position, but a removal at or
  after that position makes the version due for rotation, so no host re-keys under it.
- **Recovery KDF bounds.** Readers refuse a record outside m 19 456–262 144 KiB, t 1–10,
  p 1–4: the record is Edge data and must not make a phone allocate gigabytes.
- **Rotation recipients** are the previous version's recipients still in the chain with
  the same chain key (allowed receive-only members included), every full-control member,
  and `recovery`: the same end state as §3.6 followed by the §3.5 handover.
- **Envelope refusals.** Checked in order: fewer than 4 bytes or another magic
  `not_envelope`; under 28 bytes `truncated`; version, kind (01–07), algorithm, flags;
  under 44 bytes `truncated`; a kind the context doesn't expect `wrong_kind` (the reserved
  kinds 05–07 parse but fit no current context); `unknown_key`; `failed_authentication`.
- **Sealed fields.** The completeness test (`crates/e2e/tests/fields_complete.rs`) reads the
  row structs from `crates/proto/src` and `crates/doc/src/registry/rows.rs`, requires every
  field of every row kind in `SEALED_FIELDS` and every text-capable field inside a plain
  field's type to be classified, and every registry `KIND_*` constant to be listed. It
  found the `botNotes` kind and the `child.profile`, `botNotes.source` and
  `memoryStores.lastPass` cases above. A `null` value is written plain (`fSealed: null`),
  and an absent or `null` plain field counts as its stand-in. "Suggest one" prints the 20
  symbols in groups of four: `XXXX-XXXX-XXXX-XXXX-XXXX`.

### Step 3: engine and Edge

- Edge: `room-routes.ts` (`e2e1` entry; chat2 `stub` sub-route), `chat/chat-room.ts` (mode
  `e2e1` checks, stub mode, `stub` in `state`), `chat/chat-wipe.ts` + `registry/chat-wipes.ts`
  + `ops/` (both rooms), `trust/trust-room.ts` (tables, routes, `e2eHead`), `registry/registry-room.ts`
  (`device_seen`, `state.clients`), `wrangler.jsonc` (`E2E_NEW_CHATS = "off"`). Tests in
  `apps/edge/test/workerd/` and the golden route test in `src/index.test.ts`.
- Sync: `crates/sync/src/chat_client*` (a `RoomCipher` the client calls on push, row,
  checkpoint and frontier; stub detection; room selection), `crates/sync/src/store.rs`
  (`room` columns), `crates/sync/src/registry*` (`caps`, `clients`).
- Doc: `crates/doc/src/registry.rs` (seal on write, unseal on read through a `Sealer` the
  engine provides).
- Engine: new `crates/engine/src/e2e/` (`keyring.rs`: TrustRoom sync, envelopes for members,
  rotation, receive-only allowance; `sealer.rs`: key resolution per row), chat creation paths
  inheriting `e2e` (`host/workspace_host/entities.rs`, forks, side chats, subagents,
  `bots/topics/rollover.rs`, memory passes), stub posting, `auth.rs` (stand-in `asking`),
  `rpc/relay.rs` + `crates/rpc/src/lib.rs` (`chat_content`), `host/doc_host/migration.rs`
  (refusal), `devices` row `caps`. RPCs: `GetEncryptionState`, `SetUpEncryption`,
  `UnlockEncryption`, `ChangeRecoveryPassphrase`, `RotateKeys`, `AllowDeviceKey`,
  `SetNewChatsEncrypted`, `GetChatEncryption` (local and relayed, Noise only), Mutate
  `encryptChat` / `cancelEncryptChat`.
- The host creates encrypted chats only when `E2E_NEW_CHATS` isn't `off` and the policy or
  the request says so; conversion code lands in step 5.

### Step 3: Edge as built (2026-11-29)

What the clients and the engine code against (`apps/edge`, commit `7700a349`; iOS
pin `b36cbad2`). Not deployed.

**Rooms** (`room-routes.ts`, `chat/chat-room.ts`). The route table alone sets the
ChatRoom's `mode`: a client's own `mode` parameter is dropped on every chat route.

| Request | Forwarded to | Answers |
|---|---|---|
| `GET /e2e1/:chatId/ws?device=` (upgrade) | `e2e1/{chatId}` `/ws?chatId=&device=&mode=e2e1` | the chat2 protocol |
| `GET\|POST /e2e1/:chatId/checkpoint`, `GET\|POST /e2e1/:chatId/rows`, `GET /e2e1/:chatId/stats`, `POST /e2e1/:chatId/reset` | the same path, the caller's query plus `mode=e2e1` | as chat2 |
| `/e2e1/:chatId/{tail,diff,stub,internal/*}` | — | 404 |
| `POST /chat2/:chatId/stub` (body = stub snapshot ≤ 256 KiB, header `x-chat2-frontier` = standard base64, may be empty) | `chat2/{chatId}` `/stub?chatId=` | `{ok, headSeq, r2Deleted}`; 400 `bad_chat` / `bad_frontier` / `empty` / `stub_is_envelope`; 403; 409 `{error:"e2e1"}`; 413; 502 `{error:"r2"}` (retry: idempotent) |

- An `e2e1` room stores `meta.mode = "e2e1"` when it is claimed and checks every write
  with `checkHeader` (no key, no cryptography): WS `push` that isn't a row envelope →
  `error{code:"bad_push", message, batchId}`; `POST /rows` → 400
  `{error:"bad_push", reason, batchId}`; `POST /checkpoint` whose body isn't a
  checkpoint envelope or whose frontier isn't a frontier envelope (an empty frontier is
  refused) → 400 `{error:"bad_envelope", reason}`; `PUT tail|diff` → 400
  `{error:"e2e1"}`. `reason` is the step-2 refusal (`not_envelope`, `truncated`,
  `wrong_kind`, …). A presence payload that is neither empty nor kind 07 is dropped
  without an error frame (presence has no batch to retire). `/stats` and the internal
  probe gain `mode` (`chat2`, `e2e1`, `stub`).
- The stub, inside `blockConcurrencyWhile`: sockets closed with 4410 ("chat encrypted"),
  alarm, rows, blobs and every `meta` key but the owner dropped, the body installed as
  the checkpoint at `checkpointSeq = seqFloor = headSeq =` the old `headSeq`,
  `meta.mode = "stub"`. Then the room itself (not the Worker route) deletes, with
  `deleteChatR2`, its backup `backup/chat2/{doId}/latest.json`, the retired s2 backup
  `backup/{chatId}/latest.loro` and `blob/{userId}/{chatId}/`. A stub room's `state` (WS
  and `GET /rows`) adds `stub: "e2e1"`; pushes answer `bad_push` with the batch id;
  `POST /rows`, `POST /checkpoint`, `PUT tail|diff` and `POST /reset` answer 409
  `{error:"stub"}`; it keeps no nightly backup. Posting again replaces the stub.

**Cloud delete** (`chat/chat-wipe.ts`, `registry/chat-wipes.ts`, `ops/orphan-sweep.ts`).
`chatRoomNames(chatId)` = `["chat2/{id}", "e2e1/{id}"]`; a deleted chat's wipe empties
both (`wipeChatRooms`) and deletes both backups. An `e2e1` room is a ChatRoom, so its
backup sits in the same family under its own DO id, and the sweep's `chat2` family
lists both rooms' backups and maps both DO ids to the chat. A room another user owns is
left alone with its backup (`chat_wipes.rooms` records which rooms were ours; the chat
is `skipped` only when none was). A chat's key wraps live on its `chats` row, which the
tombstone already empties.

**TrustRoom** (`trust/trust-e2e.ts`; owner auth, `/trust/*` → `t1/{userId}`). Bodies
≤ 64 KiB, ≤ 64 envelopes per write.

| Route | Body | Answer |
|---|---|---|
| `GET /trust/e2e` | — | `{head, keys: [AkRecord], envelopes: [KeyEnvelope], recovery: RecoveryRecord \| null, policy: PolicyRecord \| null, newChats: "off" \| "manual" \| "auto"}` |
| `POST /trust/e2e/keys` | `{expect, key, envelopes?}` | `{head}`; 409 `{error:"conflict", head}` when `expect` isn't the newest version |
| `PUT /trust/e2e/envelopes` | `{envelopes}` | `{ok, inserted, head}` (insert-or-ignore on `(version, to, toKey)`) |
| `PUT /trust/e2e/recovery` | `{expectRev, recovery, envelopes?}` | `{rev, head}`; 409 `{error:"conflict", head}` |
| `PUT /trust/e2e/policy` | `{expectRev, policy}` | `{rev, head}`; 409 `{error:"conflict", head}` |

`head` (`E2eHead`) = `{keys, recoveryRev, policyRev, rev}`: newest AK version, the two
revisions (0 = none), and `rev`, bumped by every accepted change. Refusals are 400
`{error:"invalid", reason, index?}` (`index` = the envelope at fault; nothing of a
refused request is stored): `malformed …`, `version` / `rev` (not `expect + 1`),
`chain_regression` (a version naming an older chain position than the previous one),
the step-2 signer reasons (`chain_behind`, `signer_not_member`, `signer_receive_only`,
`bad_signature`), `unknown_version`, `wrong_version`, `recipient_not_member`,
`wrong_recipient_key`, `no_recovery_record`, `wrong_recovery_key`, `not_recovery`,
`recovery_envelope_missing`, `too many envelopes`; 409 `{error:"full"}` past 4,096
versions or 16,384 envelopes; 413 too large. The rules:

- Every record needs the signature of a **current** full-control member of the Edge's
  chain; an AK record must in addition be valid at the `chainSeq` it names (step 2),
  and `chainSeq` never decreases from one version to the next.
- An envelope's `to` is a current member (full control or receive-only) and `toKey` its
  `dhPub` in the chain, or `recovery` and `toKey` the current recovery record's `pub`.
  So **setup is two writes**: `POST /keys {expect: 0}` with the members' envelopes, then
  `PUT /recovery {expectRev: 0}` with the recovery envelope (a `recovery` envelope
  before a recovery record exists is refused). A rotation's `POST /keys` may carry the
  recovery envelope for the current key.
- `PUT /recovery` takes only `recovery` envelopes sealed to the new `pub`, requires one
  for the newest AK version (in the request, or already stored for a re-signed record
  with the same `pub`), and deletes the recovery envelopes of every other `pub`.
- `GET /trust/chain` answers `{entries, e2eHead}`; the room-to-room `/head` answer and
  the chain-head push to subscribed RegistryRooms carry `e2e` (the same head), also
  after every accepted e2e write.

**RegistryRoom** (`registry/registry-room.ts`). A hello's caps are kept if they match
`[a-z0-9][a-z0-9._-]{0,31}` (at most 16). `device_seen(device PK, at, caps JSON)` is
written on a device's first hello, when its caps change, and otherwise at most once an
hour; rows older than 90 days are dropped, at most 1,024 kept. A hello declaring `e2e1`
gets `state.clients: [{device, at, caps}]` (seen in 90 days, newest first, at most 64);
others get the `state` they got before. A socket declaring both `trust` and `e2e1` gets
`state.trust = {length, e2e: E2eHead}` (once the room knows the head) and
`{t:"trust", length, e2e}` frames for chain **and** key changes; a `trust`-only socket
still gets `{t:"trust", length}` for chain growth only.

**Switch.** `wrangler.jsonc` `vars.E2E_NEW_CHATS` (`"off"` as built; `"manual"` in production
since 2026-12-05); anything but `manual` /
`auto` reads as `off`. Locally: `npm run dev -- --var E2E_NEW_CHATS:manual` (the dev
script already passes `--var AUTH_MODE:dev`; [Local Edge](../development/local-edge.md)
needs no change).

**Push (§7).** No Edge change: the event handler already keeps only `questionOf(asking)`
(`requestId`, `fromChatId`) in `eventState:` and the subagents' mode, status and time.
A workerd test pins that a full `asking.goal` sent by any host leaves no trace.

**The canary check (§14.3), test only.** `apps/edge/test/canary/` is a separate Worker
(`cypher-edge-canary`: no account, route or workers.dev URL) whose Durable Objects are
the production classes plus an internal dump path; each records its id in R2 under
`__canary/do/` on its first request. `GET /__canary/dump` (only with `CANARY_DUMP=on` and
`AUTH_MODE=dev`) answers `{at, durableObjects: [{className, id, tables: {name: rows},
kv}], r2: [{key, size, b64}]}`, bytes as `{b64}`. The production Worker has no such
route (route test) and its rooms don't answer the path. To run it:

```sh
cd apps/edge
npm run dev:canary          # 127.0.0.1:27650, AUTH_MODE=dev, E2E_NEW_CHATS=manual, state in .wrangler/canary-state
# point the scripted clients at it (CYPHER_DEV_EDGE_URL=http://127.0.0.1:27650, bearer user@org), run the session, then:
node scripts/canary-scan.mjs --url http://127.0.0.1:27650 --out dump.json CANARY-1 CANARY-2 …
```

The scan searches every stored value raw, inside base64 (R2 backups, `e2e1:` fields),
in a ChatRoom's chunked blobs put back together, and in each room's checkpoint plus
rows imported into one Loro doc (snapshots can compress text); it prints
`{hits, scanned}` and exits 1 on any hit. Inside the agent sandbox, `wrangler dev` also
needs `WRANGLER_REGISTRY_PATH` and `WRANGLER_LOG_PATH` pointed at a writable directory.

**Shipped iOS decoders.** `apps/ios/CypherTests/Sync/ShippedDecoderTests.swift` copies
build 52's decoders and runs them on the stub's `state`, a `bad_push` frame, a stub doc
of the §5.2 shape (built in the test: the host's own stub bytes don't exist yet) and the
sealed rows of `e2e-rows-v1.json`: the state decodes and plans a checkpoint load within
`headSeq`, the batch is retired, the stub shows one assistant message with the
placeholder, the chat lists as "加密聊天" with its child link, the sessions row keeps
its subagents and question, `bots` and `memoryStores` rows stay, the plan record is
dropped.

**What the Edge sees, beyond §6.3:** per `e2e1` row its size, time, device, batch id and
the 8-byte key id in the header (so when a chat was re-keyed); the policy value
(`newChats`) in plaintext; each device's caps and hourly hello times; the plaintext a
shipped client pushes into a stub (refused, not stored).

**Deviations from the sections above:** the head gains `rev` (an envelope write changes
none of the design's three numbers); the Edge accepts new key records only from current
full-control members and checks recipients (stricter than a reader, which still accepts
envelopes from members since removed); setup writes the recovery envelope with the
recovery record; the stub's R2 deletes run in the ChatRoom; `e2e1` backups share the
`backup/chat2/` family; refused presence is dropped silently; a wipe now costs two
ChatRoom calls, so `WIPES_PER_ALARM` is 3. Not done: account-level key records are not
deleted with an account — the Edge has no account-delete path (the trust chain isn't
either).

### Step 3: Engine as built (2026-11-29)

What the Rust side settled (commits `056a807e`, `13f0c993` and the test/doc commit after
them). Clients (step 4) code against the RPCs and shapes below.

**Sync** (`crates/sync`).

- `chat_client::RoomCipher` over a `ChatKeys` source (`write_key`, `read_keys`,
  `refresh`; answered from a cache, the client may call it under its own lock). The
  client seals each push when the frame is built (WS and `POST /rows`), so the outbox
  keeps plaintext and a batch can move rooms; opens every `row` frame with the frame's
  `batchId` and `device` as binding (refresh once on an unknown key id, then skip: cursor
  advances, `stats().unreadable_rows` counts it, log `e2e: row failed authentication`);
  opens the `state` frontier and the downloaded checkpoint and redials a torn pair (also
  when the frontier didn't open). `ChatClient::connect_sealed_via_transport` dials a room
  with it. `RoomCipher::seal_checkpoint` gives the body and the `x-chat2-frontier` bytes.
- Stub: a plaintext client whose `state` carries `stub` imports nothing, sends
  `ChatEvent::Stubbed`, sets `stats().stubbed` (the durable signal: the event can fire
  before a subscriber exists) and stops.
- Store: `cursor_rooms(doc_id, room)` instead of a `room` column: `switch_cursor_room`
  zeroes the cursor in the same transaction when the room changes, so another room's
  cursor reads as 0 (same rule as §5.3). The outbox stays room-agnostic (§4.4 "batches
  move"). `e2e_stubs(doc_id, posted_at)` marks a posted stub.
- Registry: hello `caps: ["trust", "e2e1"]` (`registry::frames::CAPS`);
  `RegistryClient::clients()` = the last `state.clients`.

**Doc** (`crates/doc`). `Sealer` (`keys(kind, id, e2e) → RowKeys {read, write}`,
`new_row(kind, id, inherited, requested) → Option<RowE2e>`) set on `RegistryDoc`.
Writes seal in `write`/`put_record`/`update_record`/`write_session` (sizes measured
after sealing); reads unseal in `overlay_row`, so every typed reader is unchanged. A
row's key row is found in the replica (`chats` own / same id, `bots` by `botId`,
`memoryStores` own); fields are sealed only when that row's `e2e.state` is `on`.
Without a write key (no sealer yet: the engine's boot recovery runs before the key ring is
attached; or no key for the row) a sealed field is never written plain: a cleared one is
written as `f: null, fSealed: null` (nothing to hide, and a stale sealed value must not
outlive it); a value is held per row and field and written sealed as soon as a key opens
(`set_sealer`, `write_held`, which the engine runs on every key-ring or registry change);
a value that is its own stand-in, or whose stand-in is what the row shows for a field this
device can't open (a read written back), is left out. Up to 0.4.12 every sealed field,
clears included, was dropped (docs/development/boot-recovery-sealer.md). §6.2: reads flag plain writes newer than their sealed field;
`reseal_due()` (run after every chats change) seals them again. New rows: `upsert_chat_with
(chat, NewRow {from, encrypted})` asks the sealer when the row doesn't exist yet;
inheritance = parent (`child`), `from` (fork, side chat), workspace (`bot` marker), topic
or store (`memory` marker). `upsert_bot` asks too. `e2e_stub(chatId, createdAt)` builds
the stub (fixed peer `0x0e2e574500000001`, one complete assistant message, `meta.epoch =
2`). Devices row gains `caps`.

**Engine** (`crates/engine/src/e2e/`).

- `Keyring` (per user: `{device_root}/trust/<user>/e2e-keys.json` secret + `e2e-state.json`
  with the newest verified policy, sticky). Sync = `GET /trust/e2e`, verify against the
  chain, open an envelope sealed to this device, keep the newest policy; then, as a
  full-control key holder: rotate when a removal is newer than the newest version's
  `chainSeq` (`POST /keys`, re-key hook), hand envelopes to members without one, re-sign a
  policy it had verified whose signer left, and write the default under `auto` when the
  §8.2 rule holds. Runs on start, on every chain change, on every registry `trust` report
  and every 5 min. Recovery records are not re-signed automatically (only one this
  device verified itself could be; left to Settings).
- `RegistrySealer`: inherited rows are always encrypted (when the key is held); other
  new rows only while `E2E_NEW_CHATS != off`, by the request, else the policy. A host
  without the key creates plaintext rows (§10.2). The creating device mints the key, also
  for a chat it creates on another host (the row is new, so there is no second writer):
  a deviation from "only the host mints".
- Rooms (`host/doc_host/chat2_sync.rs`): each dial picks `chat2`, `e2e1` (with
  `ChatRoomKeys`, refreshed every 30 s and on key-ring changes) or waits for a key
  (`Locked`); a stubbed `chat2` sends the dial to `e2e1`. The host posts the stub before
  its first `e2e1` push (retried, then marked). Threshold, bootstrap and topic-seal
  checkpoints go to `e2e1` sealed.
- Notification events: `WorkspaceHost::notify_session_event` sends `asking_stand_in`
  (`requestId`, `askedAt`, `fromChatId`) for an encrypted chat (the one place every event
  passes; `auth.rs` is unchanged).
- Relay: `MethodSpec.chat_content` / `noise_only` (`crates/rpc`), every method classified
  (`NOT_CHAT_CONTENT` lists the rest; a test fails on a new one). `cypher_rpc::PlaintextLink`
  marks calls on a non-Noise conn; `RelayRpc` refuses `chat_content` calls naming an
  encrypted chat (`chatId`, any `…ChatId`) or workspace (`botId`), or naming none while
  this device holds the key, with `e2e_requires_paired: …`; `noise_only` methods always.
  Gap: a side chat named only by its own ephemeral id isn't recognised as its parent's.
- Migration (`session/migrations.rs`) refuses a destination device without an envelope
  for the newest version; a host without the key rejects every command of an encrypted
  chat with "This device can't read encrypted chats. Unlock it in Settings → Encryption.".
- Plaintext on the host: runs, `search_history`/`read_history`, memory passes and topic
  summaries read local docs; Pi runtime and Claude driver call only the engine (no change).

**RPCs** (all forwardable, `noise_only`; passphrase methods also `credentials`).
Answers are `EncryptionState` unless noted (`crates/proto/src/encryption.rs`):

| Method | Params | Answer |
|---|---|---|
| `GetEncryptionState` | — | `EncryptionState` |
| `WatchEncryptionState` | — | stream of `EncryptionState` |
| `SetUpEncryption` | `{passphrase}` | mints AK v1 if none (`POST /keys {expect:0}`), then the recovery record (`PUT /recovery`) |
| `UnlockEncryption` | `{passphrase}` | opens the newest `recovery` envelope; a member then writes its own |
| `ChangeRecoveryPassphrase` | `{passphrase}` | new record `rev + 1` and envelope |
| `RotateKeys` | — | mints the next version now, re-keys hosted rows |
| `AllowDeviceKey` | `{deviceId}` | envelope to a (receive-only) member |
| `SetNewChatsEncrypted` | `{encrypted}` | new signed policy `rev + 1` |
| `GetChatEncryption` | `{chatId}` | `ChatEncryption {chatId, encrypted, state?, since?, readable, hostedHere}` |

`EncryptionState` = `{switch: "off"|"manual"|"auto", member, keyHeld, keyVersion?,
publishedVersion, recoverySet, newChatsEncrypted, policy?: {newChats, since, rev}, ready,
missing: ["switchNotAuto"|"noAccountKey"|"noRecovery"], devices: [{deviceId, name?, state:
"canRead"|"waitingForKey"|"receiveOnly"|"olderCypher"|"notInGroup", seenAt?, blocksDefault,
isSelf}], synced, error?}`. Mutate: `createChat` gains `encrypted?: bool`; `encryptChat
{chatId}` writes `encryptRequestedAt` (refused while the switch is `off`),
`cancelEncryptChat {chatId}` clears it; nothing converts yet (step 5).

**Tests.** `crates/sync`: cipher round trips, a sealed join (rows that don't open skipped,
cursor advanced), torn pair redial, stub dial, per-room cursor; `tests/shipped_decoders.rs`
(0.4.10 copies). `crates/doc`: sealed chat/session/record rows, no plaintext without a key,
§6.2 reseal, the stub doc. `crates/engine`: `tests/it/e2e/encrypted_chats.rs` (two engines
through an in-process Edge, `support/e2e_edge.rs`: e2e1 header checks, stub mode,
registry proxy; canaries scanned in every stored byte; plaintext chat unchanged; history
tools; inheritance; rotation; keyless host; migration; stand-in asking; recovery unlock),
`rpc/relay.rs` guard test. **The §14.3 canary check ran once against `wrangler dev`** (the
canary Worker, port 27652, private state): `tests/it/e2e/live_edge.rs` (`--ignored`,
`CYPHER_E2E_LIVE_EDGE`) set up keys on the real TrustRoom, synced an encrypted chat between
two engines through real `e2e1` rooms (sealed checkpoint accepted by the header check),
wrote title, messages, a child task, workspace name and instructions, a plan, a topic
summary and a decision with canaries; `scripts/canary-scan.mjs` found none of them in 16
Durable Objects, and found the plaintext control chat's canary (raw, checkpoint, doc).
Memory writes were not in the script (stores are encrypted with conversion, §9.5).

**Seen on the real Edge:** a chat room claimed by one user answers 403 to another, and
`wrangler dev` crashed ("Can't read from request stream after response has been sent")
right after a 403 to `POST /e2e1/:id/rows` whose body the Worker hadn't read: local-dev
only as far as checked, for the Edge side to look at.

**Left for step 4:** the clients' UI and Swift side; `apps/cypher` `e2e_cli.rs`; the
"encryption state can't be confirmed" downgrade check (the host answers
`GetChatEncryption`; no client asks yet); a lock mark needs the chat list to carry
`encrypted` (the proto `Chat` has no `e2e` field yet; the engine reads it from the replica).
**Left for step 5:** conversion (`encryptChat` is only a request), memory stores (§9.5),
persisting the per-row seen keys (they live in memory), the 2³⁰-seal re-key counter
across sessions.

### Step 4: clients

- Desktop: Settings → Encryption (`crates/ui/src/settings/encryption.rs`), device key status
  in `settings/devices.rs`, the encryption mark (sidebar row, tab, workspace tag,
  new-session canvas; §11),
  "Encrypt this chat" / "Encrypt this workspace" menus, the `DeviceKey` Needs you item
  (`shell/bots/needs.rs`), error notices in the transcript, passphrase dialogs.
- iOS: `ChatRoomClient.swift`, `SessionStore.swift`, `DocDisk.swift`, `RoomLedger.swift`,
  `TopicDocCache.swift` (sealing hook, room selection, per-room cursor and ledger),
  `RegistryClient.swift` (`caps`, `clients`), `WorkspaceStore.swift` and
  `WorkspaceStore+Bots.swift` (unseal before decode, seal on write), `DeviceTrustStore.swift`
  (key ring in the Keychain, envelope sync), Account › Encryption, lock marks, error states.
- Headless CLI `apps/cypher/src/e2e_cli.rs`.

### Step 4: desktop as built (2026-11-29)

**Wire (what iOS mirrors).** The proto `Chat` (the `WatchChats` frame) gains one field,
`encryption`, derived on read from the row's `e2e.state` and `encryptRequestedAt` and never
written back by the chat writers:

| `encryption` | Row | Clients show |
|---|---|---|
| absent | no `e2e`, no `encryptRequestedAt` | nothing |
| `"on"` | `e2e.state = "on"` | the lock (since 2026-12-05 only where it differs from the account's default, §11) |
| `"converting"` | `e2e.state = "converting"` | "Encrypting…" |
| `"requested"` | `encryptRequestedAt` set, no `e2e` | "Encryption requested" |

Any other string decodes as `Other` and shows nothing (a newer state). iOS reads the
registry row itself, so it applies the same table to `e2e.state` / `encryptRequestedAt`.

**Engine changes the desktop needed** (commit `77ac70b9`):

- `keyring::device_statuses` is the pure rule behind `EncryptionState.devices`. A member
  whose registry hello lacks `e2e1` now reads `olderCypher` even while it holds an envelope:
  full-control members are handed one automatically, so a shipped iPhone in the group used
  to read `canRead` while it couldn't open anything.
- `publishedVersion` also counts key records this device can't verify. It is display only
  (nothing trusts it): a device outside the group read "Encryption is off" next to chats
  marked encrypted.
- `UnlockEncryption` on a device outside the group answers "Pair this device with your
  others first: until then it can't check your recovery record." (`UNLOCK_NEEDS_PAIRING`)
  instead of `signer_not_member`. Device trust adopts the server's chain only through a
  pairing welcome, so such a device has no chain to verify the recovery record against.

**Desktop UI** (`crates/ui`; the rules and wording in `src/encryption.rs`, pure and
unit-tested; commit `b76fb307`):

| Where | What |
|---|---|
| `AppState.encryption` | `WatchEncryptionState`, with the update watch's capped backoff (a local or signed-out engine doesn't serve it); copied into project windows and session contexts |
| Settings → Encryption (`settings/encryption.rs`) | Status: title + one line ("This device holds the key.", "… doesn't have the key yet …", "… isn't paired with your others yet …"). Off: **Turn on encryption** opens one dialog that sets the recovery passphrase with it (typed twice or **Suggest one**, shown once as a copyable code; the engine's 12-character rule via `cypher_e2e::recovery::validate`). On: Recovery passphrase (**Check** = `UnlockEncryption`, **Change**/**Set**), **Encrypt new chats** switch (`SetNewChatsEncrypted`; shown only while the switch isn't `off`) with one line per device that blocks the default (§8.2 wording, devices outside the group named from their registry row), **Rotate keys**. Locked (member): **Unlock with recovery passphrase**. Wrong passphrase: the engine's "That passphrase doesn't open your keys." under the field |
| Settings → Devices | each row's key standing in its meta line (lock glyph, neutral ink): "Reads encrypted chats", "Waiting for the key", "Can't read encrypted chats", "Older Cypher: can't read encrypted chats", "Not in your device group"; **Allow** (`AllowDeviceKey`) on a receive-only member when this device may hand out the key |
| Needs you | `Need::DeviceKey(device)` (a UI-side need, not `cypher_proto::NeedsYou`: it is account state, not a workspace record) on every workspace's card while a receive-only member lacks the key and this device can allow it: **Not now** (puts it off for this run of the app) / **Allow**. Counted once in the logo's "other workspaces" tally |
| Encryption mark | (as revised by the lock-mark follow-up, 2026-12-05; §11, §15 Q15) only where the chat differs from the account's default: the lock (encrypted under a plaintext default) or the open lock `lock-open` (plaintext under an encrypted default), neutral ink, via `shell::render::encryption_mark` from `cypher_proto::EncryptionBadge`: the sidebar row (beside the pin; the glyph's own tooltip, "End-to-end encrypted. Cloudflare and the Cypher server can't read this chat." / "Not end-to-end encrypted. Cloudflare and the Cypher server can read this chat."), the tab (the tab's tooltip adds "End-to-end encrypted. … ‹host› and the model provider can." for every encrypted chat, marked or not, and the plaintext sentence where the chat differs: `encryption::tab_explanation`), the workspace's tag in the sidebar header (its own chat's mark; topics follow it). Nothing before `WatchEncryptionState`'s first frame |
| New-session canvas | under the target selectors, only where the chat will differ from the default (`NewChatEncryption::mark`): an encrypted default whose host can encrypt shows nothing; an "Encrypted" switch while the default is plaintext and the write path is on ("Not encrypted" while off, the lock and "End-to-end encrypted" once on); the open lock and "Not encrypted. ‹host› can't read encrypted chats yet." when the default encrypts but the host can't (then `createChat {encrypted:false}`). `createChat` carries what the canvas showed |
| Menus | chat row: **Encrypt this chat…** (not on workspace chats or children); workspace tag: **Encrypt this workspace…**, which is `encryptChat` on the workspace's own chat (no `bots` request field: step 5 treats a request on `bots.chatId` as the whole workspace, §9.4). Both open a one-time explanation naming each device on an older Cypher. While requested: **Cancel encryption** (`cancelEncryptChat`) and the strip under the transcript says "Encryption requested. ‹host› encrypts it once it can convert chats." ("Encrypting…" while converting; step 5 reworded it and offers Cancel while converting too) |
| A chat this device can't open | instead of an empty transcript: the lock, "Encrypted", "Waiting for one of your devices to share the key." + **Unlock with recovery passphrase** (member), or "This device isn't paired with your others yet. Pair it to get the key." + **Pair this device** (outside the group); its composer is hidden |

**CLI** (`apps/cypher/src/e2e_cli.rs`, commit `3594ea10`): `cypher e2e [status]`, `setup
[--suggest]`, `unlock`, `change-passphrase [--suggest]`, `allow <device>`, `rotate`,
`new-chats on|off`. Passphrases without echo on a terminal, or one stdin line
(`printf '%s\n' "$PASS" | cypher e2e unlock`), for the step-5 live test and Linux.

**Seen on a private dev instance** against a local `wrangler dev` (`E2E_NEW_CHATS=manual`):
turning encryption on (dialog, short-passphrase hint, suggested passphrase), Settings on,
wrong passphrase on Check, the canvas switch and the default-encrypted line, an encrypted
chat's lock in the sidebar and tab (tooltip), Encrypt this chat → confirmation →
`encryptRequestedAt` written (the menu turns to Cancel), the Devices key line, the
blocking-device line, the workspace tag's lock, and on a second, unpaired instance the
stand-in title "加密聊天", the locked chat and the Locked status. `cypher e2e status` and
`unlock` ran against both engines.

**Left for step 5:** conversion (requests stay requested); a device outside the group
can't unlock with the passphrase (above; §3.7's "every device lost" path needs the engine
to check the recovery record some other way, Q11); the `DeviceKey` item and Allow were
tested only (a receive-only member always held the key before it could be made
receive-only in the live setup); the "encryption can't be confirmed" downgrade check (no
client calls `GetChatEncryption` yet); "Some messages couldn't be verified" (the engine
counts `unreadable_rows` but doesn't report them to clients); "Encrypt existing chats…"
(Q13).

### Step 4: iOS as built (2026-11-29)

The phone talks to the Edge (registry, chat rooms, TrustRoom) itself and calls none of
the engine's encryption RPCs: it is a key holder in its own right (§3.5).

**Keys** (`apps/ios/Cypher/Sync/E2EKeyring.swift`; the TrustRoom routes are an
`E2EEdge` extension of `HTTPTrustEdge` in `DeviceTrustStore.swift`).

- `E2EKeyring` (main actor, one per signed-in user, `AppConfig.e2e`) keeps the ring in the
  Keychain item `e2eKeys` (this device only, after first unlock; `{user, ring}`, the ring in
  the desktop's `e2e-keys.json` form) and, in `Application Support/trust/<user>-e2e.json`,
  the newest verified policy (sticky) and the chats seen encrypted. Sign-out deletes both.
- Sync = `GET /trust/e2e`, records verified as a prefix against the phone's own chain
  (`DeviceTrustStore.trustEntries`, only while paired), the newest envelope sealed to the
  phone's chain `dhPub` opened and the ring walked, the newest policy kept. Then, as a
  full-control member holding the newest version, `PUT /envelopes` for every full-control
  member without one (the handover; also the phone's own after a passphrase unlock). Runs at
  start, every 5 min, on every adopted chain (`DeviceTrustStore.onChainChange`) and on a
  registry `trust` frame whose `e2e.rev` moved.
- Owner actions (Account › Encryption): **Turn on** = `POST /keys {expect: 0}` with AK v1
  sealed to every full-control member, then `PUT /recovery {expectRev: 0}` with its
  envelope (Argon2id on the phone, off the main actor); **Change** = a new record
  `rev + 1`; **Check** = derive and compare `pub`, nothing written; **Unlock** = verify the
  record against the chain, derive, open the newest `recovery` envelope, walk the ring;
  **Encrypt new chats** = a policy record `rev + 1` signed by the phone. Refusals read as
  the engine's `refusal_text` ("That passphrase doesn't open your keys.", "Use at least
  12 characters.", "Encryption isn't available on this server yet.", …).
- `E2EKeyCache` (lock-protected, `Sendable`) is what the registry replica and the rooms
  read: `keys(kind, id, e2e) → {read, write}` (the row's keys unioned with every key seen
  for it, unwrapped once), `mint(kind, id)` for a new row, and a cache of opened sealed
  values (one ciphertext under one binding never changes).

**Rooms** (`ChatRoomClient.swift`, `E2ERoom.swift`, `SessionStore.swift`, `DocDisk.swift`,
`RoomLedger.swift`, `TopicDocCache.swift`).

- `E2ERoomChoice.of(e2e, stubbed, keys)`: no `e2e` or `converting` → `chat2`; `on` with a
  key → `e2e1`; `on` without one, or a `chat2` that answered `state.stub` before the row
  arrived → `locked` (nothing dials; the store says `encryption == .locked`). The store
  re-decides after every registry projection and every ring change (`reconsiderRoom`).
- `E2ERoomCipher` is the hook: pushes sealed when the frame is built (WS `push`, HTTP
  `POST /rows`; no write key → the batch stays queued), rows opened with the frame's
  `batchId`/`device` (one key refresh on `unknown_key`, then skipped with the cursor
  advanced: `Delegate.skipRow`, counted in `SessionStore.unreadableRows`, logged "e2e: row
  failed authentication"), the `state` frontier opened (one that doesn't open contains
  nothing) and the downloaded checkpoint opened and paired with it (torn → the load fails →
  redial). The ledger, `containsFrontier` and the doc only ever see plaintext. Stream
  previews are off in `e2e1`.
- Stub: a plaintext client whose `state` carries `stub` imports nothing, stops and calls
  `Delegate.stubbed`; the store marks the chat stubbed and re-decides.
- Per-room cursor: `c2_<id>.loro`'s magic names the room (`C2SNAP01` chat2, `C2SNAPE1`
  e2e1, same layout); the ledger (`c2_<id>.room`) carries `room`. A switch zeroes the cursor
  (honest), starts an empty ledger for the new room and keeps the doc; the new room's heal
  sends what it lacks (the queued batches of the old client included). Closed topics
  (`TopicDocLoader`) pull from the room their row names; the cache index records the room.

**Registry** (`RegistryCore.swift`, `RegistryClient.swift`, `WorkspaceStore*.swift`).

- `RegistryDoc.sealer` (the `E2EKeyCache`): `overlayRow`/`overlayRows` unseal (key row:
  own, the chat of a `sessions` row, the `bots` row of a record's `botId`; sealed only when
  that row's `e2e.state` is `on`), `rawOverlayRow` reads ciphertext. `write` seals through
  `sealedForWrite`; without a write key it follows the desktop's rule
  (`protocol/vectors/sealed-writes-v1.json`): a cleared field is written with its sealed
  twin cleared, a value waits in `RegistryDoc.held` and is written sealed by `writeHeld`
  when the key ring changes, a value that is its own stand-in is left out. Nothing is ever
  written plain.
  `resealTitles()` does §6.2 for the one owner text field the phone reseals, chat titles.
- Hello `caps: ["trust", "e2e1"]` (`RegistryCaps.hello`); `state.clients` becomes
  `RegistryEvent.clients` (→ `E2EKeyring.clients`, the readiness input); `state.trust` and
  `trust` frames carry `e2e` (`RegistryEvent.trust(length, e2e)`). A malformed `clients` or
  key head is dropped, never the join.
- `Chat` gains `e2e` and `encryptRequestedAt` (`isEncrypted`, `encryptionMark` = the
  desktop's table above). New chats from the phone (`createChat`, quick chat) get an `e2e`
  field minted by the phone when the request (the new session sheet's switch) or else the
  policy says encrypted, the write path is on, the phone holds the key and the host holds
  an envelope for the newest version (§10.2); otherwise plaintext. "Encrypt this chat"
  writes `encryptRequestedAt` (offered under the same conditions; Cancel clears it).

**UI** (native, `Session/EncryptionViews.swift`, `Home/EncryptionSettingsView.swift`). The
marks in neutral ink (`Theme.textMuted`), as revised by the lock-mark follow-up
(2026-12-05, `Session/EncryptionBadge.swift`, §11): on Home rows only where the chat
differs from the account's default (`lock.fill` / `lock.open`, accessibility identifiers
`row-encrypted-<id>` / `row-plaintext-<id>`); in the chat header and the workspace header
(its current topic) the lock on every encrypted chat and the open lock only where a
plaintext chat differs (`forHeader`; a tap shows §11's sentence for either); the new
session sheet's line only where the chat will differ (a lock-labelled "Encrypted" switch
under a plaintext default, the open lock and "Not encrypted. ‹host› can't read encrypted
chats yet." when the host can't; no per-chat off switch under an encrypted default, §11);
the default is `E2EStatus.newChatsEncrypted` (the verified policy record), no key ring =
no mark. "Encrypting…" / "Encryption requested" before the header's location;
"Encrypt This Chat…" in the session menu with a one-time explanation (`@AppStorage
e2eEncryptExplained`); in place of the composer "Encrypted. Waiting for one of your devices
to share the key." with **Unlock with Recovery Passphrase**, or "This chat's encryption
couldn't be confirmed" (sending off until the host answers `GetChatEncryption` over Noise
with `encrypted: false`); "Some messages couldn't be verified and aren't shown." above it.
Account › Encryption: status, Turn On (passphrase set as part of it, Suggest One), the
waiting state ("Waiting for approval — approve on your desktop, or enter your recovery
passphrase."), Encrypt New Chats with one line per blocking device under `auto`, Change /
Check passphrase, each device's key state. Buttons are `NeedsCardButton` (the one decision
height). Demo: `-demo -demo-e2e` (an encrypted and a locked chat, a fixed settings state),
`-sheet encryption`; add `-demo-e2e-default` for an encrypted default (the marks turn: open
locks on the plaintext chats).

**Deviations and gaps.** The phone never rotates keys, re-signs policy or recovery
records, or writes the `auto` default (desktops do); it reseals only chat titles (§6.2 for
other owner fields it writes — decisions, reviews, run notes, edits — is left to their
hosts); recovery works only on a paired phone (the chain verifies the record), so "every
device lost" (§3.7) has no iOS path yet; the phone doesn't post stubs (hosts do, before
their first `e2e1` push); it creates the CK for a chat it creates on a host, as desktops
do (Step 3 engine note). Seen keys and confirmed-plaintext answers live in memory.

### Step 5: conversion and the live test

- `crates/engine/src/e2e/convert.rs` (state machine §9.2–9.4, memory stores §9.5),
  "Encrypt existing chats…".
- The live test (§14.4), then flip `E2E_NEW_CHATS` on the owner's go-ahead only.

### Step 5: conversion as built (2026-11-29)

Part A of step 5 (the live test is part B). Commit only, on `cypher/e2e-work`.

**The state machine** (`crates/engine/src/e2e/convert.rs`, `Converter`; started by
`EngineCore::set_e2e` on every engine with an Edge, stopped by `shutdown`). It runs on the
row's host only and wakes on every registry change (debounced 250 ms), on `encryptChat` /
`cancelEncryptChat`, and on a tick (`ConvertOptions::poll`, 30 s).

| State (stored) | What the host does to leave it | Idempotent because |
|---|---|---|
| `requested` | finds the request: a chat it hosts with `encryptRequestedAt` and no `e2e`; a workspace whose current chat (`bots.chatId`) has one; a row it hosts that is `converting` without a local row (another host started it); a memory store row with `encryptRequestedAt`. Writes `e2e = {v:1, state:"converting", keys:[fresh key]}` | an existing `e2e` field is reused, so a crash after the write keeps the key |
| `keyed` | waits until its `chat2` client is joined and caught up (`server_known`, `cursor ≥ headSeq`), then seals the doc's snapshot at V into `e2e1/{id}` as the checkpoint (`seqCovered` = the room's `headSeq`, read with `GET /e2e1/{id}/rows?after=2⁵³−1`) and stores V and the `chat2` cursor | skipped when the room's opened frontier already includes V |
| `seeded` | `RegistryDoc::switch_row_on`: `e2e.state = on`, `since = now` and the row's own text sealed with stand-ins in **one op**, then every row its key seals rewritten sealed (`reseal_row`: the chat's `sessions` row; a workspace's records). Pokes its own open client to redial | an `on` row is left as it is |
| `switched` → `draining` | pulls `GET /chat2/{id}/rows?after=<cursor>` every `poll`; each row is sealed and pushed to `e2e1` as batch `cv-{chat2 seq}` and imported into the host's doc; the cursor and the time of the last row are stored after each page. Ends once ≥ `drain_min` (10 min) after the switch and `drain_quiet` (10 min) without a row, at most `drain_max` (24 h); a closed topic has no drain | the batch id makes a re-push a duplicate; a stub answer ends the drain |
| `stubbed` | `POST /chat2/{id}/stub` with the stub and the frontier V ∪ the doc's version vector ∪ the stub's, then marks the stub posted and deletes the row (**done**) | the Edge replaces a stub |

Table `e2e_conversions` (`crates/sync/src/store.rs`, migration v6): `row_kind, row_id` (key),
`state, ck_id, seeded_version, drain_cursor, drain, switched_at, last_row_at, attempts,
last_error, next_at, created_at, parent`. `parent` is `bots/{id}` for a chat converted as part
of a workspace, and `chats/{id}` (the chat the request was made on) for a workspace row. A
failed step stores `last_error` and retries after 1 min, 15 min, 1 h, then hourly
(`ConvertOptions::retry`); waiting for the `chat2` join is not a failure.

**Where the plaintext goes.** The stub step is the wipe: the Edge's `installStub` (step 3,
unchanged) closes the sockets, drops the rows, blobs, alarm and checkpoint and deletes the
room's R2 backup, the retired s2 backup `backup/{chatId}/latest.loro` and
`blob/{userId}/{chatId}/`, through `deleteChatR2` like cloud delete. While a chat converts the
host posts no `chat2` checkpoint (threshold, bootstrap, push-rejected): a checkpoint prunes the
rows the drain still has to forward. `spawn_stub` (the new-chat path) skips a chat with a
conversion row, so only the conversion posts its stub, with the old frontier.

**Clients switch by themselves.** Engines: the joined room's loop now also watches registry
changes (`WorkspaceHost::watch_changes`) and a per-handle `room_check`; when the room the row
names differs from the one joined it drops the client and dials again (cursor per room, outbox
moves). iOS already re-decided on every projection (step 4); CypherTests
`testAChatWhoseRowSwitchesMidSessionRedialsE2e1AndKeepsItsDoc` pins chat2 → converting
(stays) → on (e2e1, cursor 0, doc kept); its one iOS change is the read-only
`SessionStore.isHydrated` the test waits on. Desktop UI: the chat menu offers **Cancel
encryption** while `converting` too (the host undoes it until the switch), and the requested
line reads "Encryption requested. ‹host› encrypts it when it's online." The marks move
requested → "Encrypting…" → lock from the row with no other client change.

**Cancel** (owner clears `encryptRequestedAt` before the switch): the host resets
`e2e1/{id}` (`POST /e2e1/{id}/reset`; 404 counts as empty) and drops `e2e`
(`RegistryDoc::clear_row_e2e`, which never clears an `on` row).

**Workspaces** (§9.4). A request on a workspace's current chat starts a `bots` row: the
workspace is keyed (`bots.e2e` converting; new topics, threads and passes are created
encrypted from then on: `inherits_encryption` accepts a converting workspace), then its chats
convert in order, each started only once the one before has switched: closed topics (botSegments
`closed`, or chats marked `thread: segment`; no drain), then the other chats whose `bot` marker
names it (threads, routine sessions), then the current topic. Their drains overlap (a deviation:
"one at a time" for the drains too would take 10 min per thread). When every chat is `on`,
`switch_row_on("bots")` seals the name and instructions and rewrites every record naming the
workspace (work, approvals, exchanges, notes, activity, routines, shortcuts, segments,
decisions). A chat hosted elsewhere is skipped with a warning. Cancel works until the first
chat switched; after that the request can't be withdrawn and a cancel is ignored.

**Memory stores** (§9.5). `Memory::write` (every tool write) and `fold_notes` (a workspace's
notes) call `encrypt_before_write` first: when the writer is an encrypted chat or a workspace
with an `e2e` field, or the store is new while the default is "encrypted", and the store isn't
encrypted, then on the store's host (`memoryStores.hostDeviceId`) the conversion runs inline up
to the switch and waits until this device's own client has left `chat2`, so the write goes
sealed; drain and stub follow in the background. On another device the write is refused ("This
memory is being encrypted by the device that keeps it; try again once it is online.") and
`encryptRequestedAt` is written on the store row for its host. Store docs pick their room and
keys from their `memoryStores` row (`WorkspaceHost::doc_e2e`, `doc_encrypted`); only the
row's host posts a store's stub or re-keys it.

**Step 3/4 leftovers done here.** Seen row keys and the per-key seal counts persist in
`{device_root}/trust/<user>/e2e-rows.json` (written within a second of a change, on shutdown,
deleted with the ring at sign-out). The joined room's 30-s key refresh adds the rows sealed
since the last look to the write key's count; at 2³⁰ the row's host appends a fresh key
(`Keyring::rekey_row_now`). `GetChatEncryption` answers `unreadableRows`, the rows of the open
chat this engine skipped because they didn't open. "Encrypt existing chats…" is not built:
it is an open owner question (Q13).

**Edge** (`apps/edge/src/router.ts`). The step-3 crash reproduced on `wrangler dev` 4.119 /
workerd 1.20260801: a 403 to a `POST /e2e1/{id}/rows` from another user logged "Uncaught
TypeError: Can't read from request stream after response has been sent" and a few requests
later `wrangler dev` exited. Cause: `forward` streamed the client's body into the Durable
Object's request; a room that answers before reading it (403, the stub's 409, a bad batch id)
left the Worker pumping the client's stream after its response had gone out. The cause is
the Worker's own code path, not the dev server, so production most likely logs the same
uncaught exception after the client got the room's answer (not checked on Cloudflare). Fix: `forward` reads the whole body first (413 above `MAX_FORWARD_BODY_BYTES`
= 16 MiB + 64 KiB, the largest checkpoint, without reading it); unit test
`src/router.test.ts`. After the fix the same requests answered 403 with no error and the
server stayed up.

**Development.** `CYPHER_E2E_DRAIN_SECS=N` (read by every engine at start,
`ConvertOptions::from_env`) makes the drain's minimum and quiet period N seconds and polls
four times as often (1–30 s); unset, a conversion takes about 10 minutes from request to
stub. Trigger a conversion with the desktop's "Encrypt this chat…" / "Encrypt this
workspace…", iOS "Encrypt This Chat…", or Mutate `encryptChat {chatId}`; the engine logs
`e2e: conversion step` per state and `e2e: stub posted` at the end.

**Tests.** `crates/engine/tests/it/e2e/conversion.rs` (in-process Edge, now with R2 backups,
blobs and `reset`): the host is stopped right after each of the six stored states and started
again on the same disk, and the conversion ends `done` under the key minted first; a straggler
pushed to `chat2` after the switch lands in `e2e1` as `cv-…` and reaches the other device;
after the stub a socket push is refused with `bad_push` + the batch id and an HTTP push with
409; no canary in any stored byte (rooms, tonight's backups, s2 backup, tool blobs, registry);
a second request is a no-op; cancel at `seeded` leaves the chat plaintext and `e2e1` empty;
a workspace with two closed topics, a thread and records converts in order and seals its
name and records; a memory write from an encrypted chat encrypts `/you` first. Unit tests:
the store table, `switch_row_on` / `clear_row_e2e` / converting-workspace inheritance, the
seen-key and seal-count persistence, pull parsing and retries, the desktop menu rule.
`live_edge::a_converted_chat_leaves_no_plaintext_on_a_real_edge` (`--ignored`) ran once
against the canary Worker on `wrangler dev`: the conversion went through the real routes
(seed, drain with a straggler, stub), and `canary-scan.mjs` found none of its three canaries
and found the control.

**Not done / gaps.** Subagent children, forks and memory-pass chats of a converted chat stay
as they were (§9 converts the chat itself; new ones inherit). A failing conversion's reason
shows only in the host's log, not on the chat. The desktop doesn't show "Some messages
couldn't be verified" yet (the count is on `GetChatEncryption`). The workspace menu still
offers Cancel after the first chat switched (the host ignores it then). The Rust client
doesn't push "what its doc has beyond the `e2e1` frontier" on switching (§9.3 step 4): the
drain covers what reached `chat2`, the outbox what didn't. The re-key at 2³⁰ seals is unit
tested for its counter, not driven end to end.

### Step 5: verification (2026-11-29)

Part B of step 5: every gate, then the live test of §14.4 on the Mac mini. Commit only, on
`cypher/e2e-work`.

**Gates** (after the fixes below): `cargo fmt --check`; workspace clippy `--all-targets -D
warnings` and the `dev-capture` clippy; `cargo test --workspace` 3,128 passed, 0 failed, 14
ignored, plus 6 that fail only in the agent sandbox (5 pty / file-watch tests in
`repos_diffs_terminals`, `device_routing::terminal_stream_proxies_over_the_relay`), which
passed when rerun outside it (6/6). Among them: ui 1,351, engine lib 510, engine it 416 + 6,
doc 149, proto 141. Pi runtime `npm test` 644/0 and `scripts/check.sh runtime` (644 + 8
bot-tools); `pi-runtime/` is unchanged since `3b5cf110`, so the package script was not run.
Edge typecheck, unit 443, workerd 139. iOS: `swift-format lint --strict` clean, the
standalone e2e vectors runner and the device-trust runner ok, CypherTests 874/0 on the
iPhone 17 simulator (before the fixes; none touched iOS). Doc links, `test_release.py`,
workflow policy + actionlint 1.7.12, crate layers, ShellCheck 0.11.0 over the 23 tracked
scripts (run directly with the cached binary: `scripts/ci/shellcheck.sh` is refused by the
agent session's guard).

**Live setup.** A local `wrangler dev` of the production Worker (port 27681, `AUTH_MODE=dev`,
`E2E_NEW_CHATS=manual`, later `auto`; `APNS_PRIVATE_KEY` set to a placeholder so the
notification path runs and stops at the key import), two current desktop dev instances in
dev mode (A = full control, B = receive-only), the current CypherDev build on a new
simulator, iOS build 52 built from `cypher-ios-v0.4.0-b52` on another new simulator, mock
harness plus the owner's Claude subscription on Haiku 4.5 (Pi Runtime 1.5.2.6 served
locally). Storage was read straight from the Edge's state directory: an APFS copy, every
Durable Object's SQLite file dumped into the canary format and searched with
`scripts/canary-scan.mjs --file` (the production Worker has no dump route). Drains ran at
`CYPHER_E2E_DRAIN_SECS=20`. Screenshots `live-*.png`.

| # | Item | Result |
|---|---|---|
| 1 | Set up encryption with a passphrase on desktop A | **Seen**: `live-01-a-encryption-off`, `-setup-dialog`, `-setup-typed`, `-encryption-on` (key version 1) |
| 2 | New chat encrypted by default, used from desktop and phone | **Seen** on desktop: under `auto` A wrote the policy once every device could read ("every device can read; new chats are encrypted", `live-02-a-default-on`), the canvas says "End-to-end encrypted" and the first send makes an encrypted chat (`live-02-a-canvas-default`, `-default-chat`). With build 52 seen by the registry, readiness names it: "An iPhone runs an older Cypher" (`live-02-a-readiness-b52`; the device list refreshes on the desktop's next registry join). One real Haiku turn in an encrypted chat. Phone: reads every encrypted chat (`live-07-phone-history`, `live-09-phone-v2-chat`). **Failed** to send from the phone: its composer can't load the host's model catalog ("Couldn't load models", `live-02-phone-sent2`); a plaintext control chat fails the same way and `ListModels` answers locally, so it is not encryption's, but its cause wasn't found |
| 3 | Edge storage holds ciphertext | **Seen** (on disk): every `e2e1` room's rows and checkpoint start `CYE1`, stubs hold the plaintext placeholder doc; 18 canaries (titles, bodies, a question, the Haiku reply, workspace name, topic text, post-rotation messages) found in none of 38 SQLite files. Control: before conversion the same scan found the old chat's and the topic's canaries in their `chat2` checkpoints and the plaintext titles in registry rows |
| 4 | Push of an encrypted chat is generic | **Tested only**: a question in an encrypted chat produced the notice (`notify_unread` holds ids and kind only); the Worker's own `sendAPNs`, run with a throwaway key and a fetch stub, builds `{"alert":{"title":"Your input is needed","body":"Open Cypher to view the session."}}` plus ids (`live-04-push-payload.json`). `simctl push` of it was refused ("Source is not authorized": the app has no notification permission on that simulator, and its Enable button stayed off) |
| 5 | Convert an old plaintext chat | **Seen** (logs + disk): requested → keyed → seeded → switched → draining → stubbed in 20 s; its `chat2` room went from 2 plaintext rows + checkpoint to a stub with 0 rows; no canary left. R2 held no backup or blobs to delete (the nightly backup alarm never fired locally): that part is **tested only** (conversion IT, workerd) |
| 6 | Workspace topic encrypted | **Seen** after fix 3: the closed topic converted first (no drain), then the `bots` row switched; topic and workspace canaries gone. A plaintext workspace's memory store (`chat2/mem-w-…`) stays plaintext until an encrypted write reaches it (§9.5, by design) |
| 7 | Pair a new phone, approve from the desktop, read history | **Seen**: code from A, typed on the new simulator, approved on A (the engine's `ApproveDevicePairing`, what Devices → Add a device calls); A handed the key over automatically ("handing the account key to members count=1", full-control device) and the phone read earlier encrypted chats (`live-07-phone-paired`, `-history`, `-encryption`). The receive-only path: A's Needs you item and Devices Allow (`live-07-a-devices-allow`, `-needs-you-devicekey`, `-after-allow`) |
| 8 | Recover with the passphrase while every key holder is offline | **Seen**: A's engine stopped, receive-only B (paired, no envelope) unlocked with the passphrase (`live-08-b-receive-only-locked2`, `-unlock-dialog`, `-unlocked-while-a-offline`) after fix 1. Every device lost: not possible (Q11) |
| 9 | Remove a device, rotated key | **Seen**: removing B made A mint AK v2 and re-key its 7 hosted rows; v2's envelopes go to A, the phone and recovery, not B (TrustRoom tables). A chat created afterwards reads "加密聊天" and `readable:false` on B, a new row in an old chat is skipped there ("row failed authentication", `unreadableRows: 1`), and B can't push ("no chat key to seal with") (`live-09-b-*`); the phone opened v2 (`live-09-phone-v2-*`) |
| 10 | Shipped client shows the placeholder | **Seen** on build 52 built from its tag: encrypted chats listed as "加密聊天", the chat shows "加密聊天，更新 Cypher 后查看" (`live-10-b52-home`, `-encrypted-chat`). Desktop 0.4.10 was built but not run: a dev-profile engine must keep its data under `~/.cypher-development/`, which this session may not create; covered by `shipped_decoders.rs` (tested only) |

**Fixes** (each with a unit test):

1. `76d81129` A paired receive-only desktop was told "This device isn't paired with your
   others yet" and offered no unlock: the UI read `EncryptionState.member` (full control)
   as "in the group". `encryption::standing` tells full control, receive-only and outside
   apart.
2. `ec24d6ae` Settings → Encryption's status line ran under its button.
3. `56677bc2` Under an "encrypted" default a plaintext workspace's `/topic` made an
   encrypted topic, and "Encrypt this workspace" (a request on that topic) was dropped as
   "already encrypted": the workspace's name, records and closed topics could never be
   encrypted. A workspace's new chats now follow its `bots` row (`in_plaintext_workspace`),
   and a request on a plaintext workspace's current chat stands for the workspace.

**Seen, not fixed:** the phone can't send (item 2, not encryption's); a removed device that
still holds the old key sees an empty transcript and a composer for a chat it can't read (the
"Some messages couldn't be verified" notice isn't drawn yet, §13 step-5 gaps); a desktop's
readiness list learns of a new old client only on its next registry join (`state.clients`
comes with the join's `state`); the desktop chat-row menu on a row with an open menu didn't
reopen in the capture driver (Encrypt this chat was triggered by Mutate; the menu itself was
seen in step 4).

### Lock mark follow-up: verification (2026-12-05)

Branch `cypher/e2e-lockmark` (from `cypher/e2e`, commit only): `c8adaa63` the shared rule
and the desktop, `44fdfb7f` iOS, `a2bcc991` the header popover fix below, then this note.

**Tested only.** `encryption-marks-v1.json` (17 cases: both defaults × encrypted, plaintext,
converting, requested and newer-version chats; no key under both defaults; records not
read; state not loaded) through `crates/proto/tests/encryption_marks_vectors.rs`, the
desktop's glyph test and iOS `EncryptionBadgeTests`. Gates: fmt, workspace clippy and the
`dev-capture` clippy, proto 173, ui 1,353, swift-format strict, CypherTests 876/0 (before
and after the fix), doc links.

**Seen** on private instances against a local `wrangler dev` (`E2E_NEW_CHATS=manual`): desktop
A (full control, key held), desktop B (outside the group), the CypherDev build on an iPhone
17 simulator paired to A; one project with a plaintext and an encrypted chat, a plaintext
("Atlas") and an encrypted ("Vault") workspace; the default flipped with
`SetNewChatsEncrypted`. Light and dark for each.

| Default | Surface | Seen |
|---|---|---|
| plaintext | desktop sidebar row, tab, workspace tag | lock on the encrypted chat and on Vault's tag; nothing on the plaintext chat or Atlas; the row glyph's tooltip |
| plaintext | desktop canvas | "Not encrypted" + switch (no glyph); switched on: the lock and "End-to-end encrypted" |
| plaintext | iOS Home rows, chat header, workspace title, new session sheet | lock on the encrypted row and header and on Vault's title; nothing on the plaintext row or header; the sheet's lock-labelled "Encrypted" switch |
| encrypted | desktop sidebar row, tab, workspace tag | nothing on the encrypted chat or Vault; the open lock on the plaintext chat, its tab and Atlas's tag; the row glyph's tooltip and both tab tooltips (the plaintext sentence; the encrypted chat's "… ‹host› and the model provider can." without a mark) |
| encrypted | desktop canvas, iOS new session sheet | no encryption line at all |
| encrypted | iOS Home rows, chat header | nothing on the encrypted row; the open lock on the plaintext row and header; the encrypted chat's header keeps its lock; both popovers |
| either | no-key lock | desktop B: the stand-in title, the locked page ("This device isn't paired with your others yet…", Pair this device); the unpaired phone: the header lock and "Encrypted. Waiting for one of your devices to share the key." |

**Fixed:** the iOS header's encrypted popover (four lines) clipped its first and last line in
both appearances: the capped width made it measure at another width than it laid out at
(`a2bcc991`, fixed 280 pt width, re-seen whole).

**Not seen** (tested only): "Not encrypted. ‹host› can't read encrypted chats yet." (needs a
host without the key under an encrypted default); the not-loaded state (a frame or two at
start); a converting or requested chat's mark.

**Seen, by design but worth knowing:** a device outside the group (desktop B, the phone
before pairing) has no verified policy record, so under the account's encrypted default it
still shows the lock on encrypted chats and no open lock on plaintext ones; the marks agree
with paired devices once it pairs (the phone switched on pairing). iOS Workspaces list rows
carry no mark (only the workspace's title does), and neither do the desktop picker's menu
rows.

## 14. Test plan

### 14.1 Shared vectors

Every vector file runs in Rust, Swift (CypherTests and the standalone runner) and, for the
header and record checks, TypeScript. A change to a format changes all three and the
vectors in one commit ([protocol/README.md](../../protocol/README.md)).

### 14.2 Unit and integration

- `crates/e2e`: every refusal reason; nonce uniqueness over 10⁶ seals; the completeness
  test over the proto structs; readiness rule cases.
- `crates/sync`: a `RoomCipher` round trip against the mock room; a row whose envelope fails
  is skipped and the cursor advances; a stub `state` switches rooms without importing; a
  cursor from `chat2` reads as 0 in `e2e1`; the torn checkpoint/frontier pair redials.
- Shipped decoders, pinned by copies (as `crates/proto/tests/topics_vectors.rs` pins 0.4.10's):
  `crates/sync/tests/shipped_decoders.rs` runs a stub room's frames, an encrypted chat's
  registry row and an encrypted workspace's records through 0.4.10's `StateHeader`,
  `RawChat`, `RawBot`, `BotWork` decoders and its error classification; iOS
  `CypherTests/Sync/ShippedDecoderTests.swift` does the same with build 52's
  `ChatStateHeader`, `handleErrorFrame` classification and `WorkspaceStore` projection.
  Expected: placeholder title and preview, stub message imported, `bad_push` retires the
  batch, leaf records dropped, `bots` row kept.
- Engine (`crates/engine/tests/it/e2e/`): new encrypted chat posts its stub before its first
  `e2e1` push (and retries offline); children, forks, topics, threads and passes inherit;
  rotation on a `remove` entry re-keys every hosted row and a CK of the removed version
  doesn't open new rows; receive-only allowance; a host without the key refuses; migration
  refuses an old target; the relay guard refuses `chat_content` on a plaintext link;
  `report_notification_event` sends the stand-in.
- Conversion: a failure injected after each step, then a restart: the machine resumes and
  ends in `done` with the same CK; stragglers pushed to chat2 during the drain land in
  `e2e1`; a shipped-shaped client pushing after the stub is refused; cancel before the
  switch leaves the chat plaintext and `e2e1` empty; a second run after `done` is a no-op;
  a workspace with closed topics, threads and records converts in order.
- Edge workerd: `e2e1` refuses non-envelopes on every write path; stub install keeps
  `headSeq`, deletes the R2 backup and blobs, answers `bad_push` with the batch id, refuses
  checkpoints and resets; cloud delete wipes both rooms and both backups; TrustRoom
  compare-and-swap races, signature and membership validation, insert-or-ignore envelopes;
  `device_seen` rate limit and `state.clients` only for `e2e1` hellos.

### 14.3 The canary check ("nothing plaintext goes back")

A test-only Worker dump (workerd tests only) of every DO's SQLite and every R2 object after a
scripted session: an encrypted chat whose title, messages, tool output, plan, decision,
topic summary, subagent task, question and memory write each contain a unique canary string;
then the same after converting a plaintext chat seeded with canaries. Pass: no canary in any
byte on the Edge (shipped clients excluded from the script). Runs in the engine IT against
`wrangler dev` in step 3 and again live in step 5.

### 14.4 Live (step 5)

On the Mac mini, private dev instances only, a local `wrangler dev` Edge on its own port,
never the installed app:

1. Two desktop dev instances (current), one iOS simulator with the current build, one iOS
   simulator with build 52 built from `cypher-ios-v0.4.0-b52`, one desktop instance built
   from `cypher-macos-v0.4.10-b1`.
2. Set up encryption on desktop A; desktop B and the phone receive envelopes; readiness
   lists the two old clients as blockers.
3. New encrypted chat on A; send from the phone; the old phone and old desktop show
   "加密聊天" and the placeholder message, their sends are refused and retired, no redial
   loop in their logs.
4. Convert a plaintext chat with canaries that the old phone has opened before; the canary
   check (§14.3) passes; the old phone sends nothing up (ledger).
5. Workspace conversion with two closed topics; Needs you items stay on current clients.
6. Recovery: delete the phone's Keychain items, unlock with the passphrase; remove desktop B
   from the group → AK v2, re-keyed chats, B's ring can't open new rows.
7. Measure: Argon2id time on the simulator and on the owner's oldest real phone if the owner
   offers one; DO/R2 sizes before and after.

Visual checks (lock mark, Settings, notices) are the owner's on a dev instance.

## 15. Open owner questions

| # | Question | Default |
|---|---|---|
| Q1 | Placeholder wording for shipped clients | Your text, Chinese only: title "加密聊天", message and preview "加密聊天，更新 Cypher 后查看", workspace "加密工作区". Alternative: bilingual ("Encrypted chat — update Cypher to view · 加密聊天，更新 Cypher 后查看") |
| Q2 | Must a recovery passphrase exist before anything is encrypted (so the default waits for it)? | Yes: setup asks for it, and `auto` waits for it. Alternative: encrypt by default without one and keep reminding (losing every device then loses those chats) |
| Q3 | Receive-only devices need an explicit Allow to read encrypted chats | Yes; full-control devices get the key when paired |
| Q4 | Removing a device re-keys every encrypted chat for new messages | Yes, history stays under the old keys; Settings suggests signing that device out too |
| Q5 | Memory stores become encrypted when an encrypted chat or workspace can write to them | Yes (otherwise facts from encrypted chats go back in plaintext); a shipped host loses access to such a store until it updates |
| Q6 | Workspace configuration text (name, instructions, routine prompts, shortcuts) is sealed with the workspace | Yes |
| Q7 | Turning encryption off for a chat | Not offered |
| Q8 | Turning the account default back to plaintext by hand | Allowed in Settings → Encryption (signed like turning it on) |
| Q9 | Converting while an old device is still active | Allowed, the confirmation names the device; alternative: blocked until it updates |
| Q10 | Networked workspaces when encrypted | Allowed, with the "not end-to-end" note; alternative: the network is off for encrypted workspaces |
| Q11 | Every device lost | This plan: the passphrase restores the keys, the device works outside the device group. Later: re-found the group with a recovery-signed record (a device-trust change) |
| Q12 | Argon2id cost | m = 64 MiB, t = 3, p = 1; t = 2 if the oldest supported iPhone takes over 1.5 s |
| Q13 | "Encrypt existing chats…" in Settings (every chat, one at a time per host) | Yes, besides "Encrypt this chat" and "Encrypt this workspace" |
| Q14 | Message content in lock-screen alerts via a Notification Service Extension | No (alerts carry no content for any chat today) |
| Q15 | Lock mark placement | Decided 2026-12-05: mark only the chats whose encryption differs from the account's default (the lock under a plaintext default, the open lock under an encrypted one; §11). Built and checked: §13 "Lock mark follow-up: verification" |

## 16. Facts in the brief that did not hold

- **"The Edge builds push text from content today."** It doesn't: alert text is fixed
  (`noticeText`) and generic for every chat. What does reach the Edge is the host's session
  event carrying the full `asking` (a goal's objective and reason), stored in `notify_kv`;
  §7 changes that.
- **"Encrypted-by-default turns on when every device reports a supporting version (registry
  devices' `version`)."** iPhones write no `devices` row, so their version is invisible there.
  Readiness uses the `e2e1` capability in every client's registry hello instead (§8.2).
- **"AAD binds user, chat id, seq or checkpoint id, and the batch."** A row's `seq` is assigned
  by the server after the client sealed it, so it can't be bound; the batch id is bound
  instead. The user id is deliberately not bound (§4.3). Checkpoints bind `seqCovered` and a
  `checkpointId`.
- **"Tool-output blobs and attachments of encrypted chats encrypted too."** Neither is stored on
  the Edge for current chats (sidecar uploads stopped in `d94eef57`; `PUT /attachments` is
  discarded); attachments go to the host over the relay. The work is to keep the relay sealed
  for encrypted chats and to delete converted chats' old blobs (§4.7, §10.3).
- **"Pairing hands the key over (reuse device-trust flows)."** The phone never approves a
  pairing, and the pairing mailbox carries only records and MACs. The key travels afterwards,
  as a signed HPKE envelope in the TrustRoom that the approver (or any key holder) writes once
  the `add` entry exists (§3.5).
- **"Unlocked with a recovery passphrase … when every device is lost."** The passphrase restores
  the keys, but device trust has no way to rejoin a group whose members are all gone (§3.7, Q11).
- **"Registry chat rows … keep titles, previews and last-message text only as ciphertext."**
  There is no separate last-message field (`lastMessagePreview` is it), and content also sits in
  `sessions` rows (`subagents[].task/progress`, `progress`, `notice`, `asking.goal`), in
  `child.task`, and in every bot record kind, which §6.1 covers.
- **Shipped clients and an unknown row kind.** chat2 rows have no kind: they are raw Loro
  updates. What the shipped clients do with undecodable bytes (§2.1) rules out putting
  ciphertext in the room they dial, hence the stub.
- [Deleting a chat's cloud data](cloud-delete.md) still says "built on `cypher/cloud-delete`,
  not deployed", but its code is on main (`9dd49359`, `5c7ed720`). Whether the Worker with it is
  deployed was not checked; conversion's wipe (§9.3) needs that Worker.
