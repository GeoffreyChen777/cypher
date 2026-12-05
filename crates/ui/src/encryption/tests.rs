use super::*;
use cypher_e2e::policy::{self, ReadinessInput};
use cypher_engine::e2e::keyring::{MemberKey, device_statuses};
use cypher_proto::EncryptionPolicy;

fn vectors() -> serde_json::Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../protocol/vectors/e2e-keys-v1.json"
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn now() -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp_millis(1_773_040_000_000).unwrap()
}

fn device(id: &str, state: DeviceKeyState) -> DeviceKeyStatus {
    DeviceKeyStatus {
        device_id: id.into(),
        name: Some(id.into()),
        state,
        seen_at: None,
        blocks_default: false,
        is_self: false,
    }
}

/// A device holding the key in a set-up account, write path on.
fn holding(switch: &str) -> EncryptionState {
    EncryptionState {
        switch: switch.into(),
        member: true,
        key_held: true,
        key_version: Some(1),
        published_version: 1,
        recovery_set: true,
        synced: true,
        devices: vec![DeviceKeyStatus {
            is_self: true,
            ..device("mac", DeviceKeyState::CanRead)
        }],
        ..Default::default()
    }
}

fn encrypted_policy(state: &mut EncryptionState) {
    state.policy = Some(EncryptionPolicy {
        new_chats: "encrypted".into(),
        since: 1,
        rev: 1,
    });
    state.new_chats_encrypted = true;
}

/// The settings state for one readiness case of the shared vectors: the
/// engine's own device lines over the rule's verdict.
fn readiness_state(case: &serde_json::Value) -> (EncryptionState, policy::Readiness) {
    let input: ReadinessInput = serde_json::from_value(case["input"].clone()).unwrap();
    let readiness = policy::readiness(&input);
    let holds = |id: &str, dh: &[u8; 32]| {
        input.newest_version.is_some_and(|v| {
            input
                .envelopes
                .iter()
                .any(|e| e.version == v && e.to == id && &e.to_key == dh)
        })
    };
    let seen = input
        .clients
        .iter()
        .map(|c| (c.device.clone(), c.at))
        .collect();
    let devices = device_statuses(
        input.members.iter().map(|m| MemberKey {
            id: &m.id,
            name: &m.id,
            receive_only: m.receive_only,
            holds: holds(&m.id, &m.dh_pub),
        }),
        &readiness,
        &seen,
        "device-a",
    );
    let state = EncryptionState {
        switch: case["input"]["switch"].as_str().unwrap().into(),
        member: true,
        key_held: true,
        published_version: input.newest_version.unwrap_or(0),
        recovery_set: input.recovery,
        ready: readiness.ready,
        missing: readiness
            .missing
            .iter()
            .map(|m| serde_json::to_value(m).unwrap().as_str().unwrap().into())
            .collect(),
        devices,
        synced: true,
        ..Default::default()
    };
    (state, readiness)
}

#[test]
fn every_readiness_vector_lists_each_blocking_device_once_in_its_words() {
    let file = vectors();
    let cases = file["policy"]["readiness"].as_array().unwrap();
    assert!(cases.len() >= 10);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let (state, readiness) = readiness_state(case);
        let shown = blockers(&state);
        let lines: Vec<String> = shown.iter().map(|d| blocker_line(d, now())).collect();
        assert_eq!(lines.len(), readiness.blockers.len(), "{name}: {lines:?}");
        for ((blocker, line), device) in readiness.blockers.iter().zip(&lines).zip(&shown) {
            assert_eq!(device.device_id, blocker.device, "{name}");
            // Members by their chain name; others by what their id says.
            assert!(line.starts_with(&device_name(device)), "{name}: {line}");
            let words = match blocker.reason {
                policy::BlockReason::OlderCypher => "runs an older Cypher (seen ",
                policy::BlockReason::NotInGroup => "isn't in your device group",
                policy::BlockReason::NoKey => "hasn't received the key yet (seen ",
            };
            assert!(line.contains(words), "{name}: {line}");
        }
        let caption = new_chats_caption(&state);
        match readiness.blockers.len() {
            0 if readiness.ready => assert_eq!(
                caption, "Every device you use can read encrypted chats.",
                "{name}"
            ),
            0 => assert!(caption.starts_with("New chats are plaintext"), "{name}"),
            1 => assert_eq!(caption, "One device can't read encrypted chats yet:"),
            n => assert_eq!(
                caption,
                format!("{n} devices can't read encrypted chats yet:")
            ),
        }
    }
}

#[test]
fn a_member_handed_a_key_it_cant_open_reads_as_an_older_cypher() {
    // "the allowed receive-only box runs an older Cypher": it holds the
    // envelope, yet it can't read, and its row must say so.
    let file = vectors();
    let case = file["policy"]["readiness"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "the allowed receive-only box runs an older Cypher")
        .unwrap();
    let (state, _) = readiness_state(case);
    assert_eq!(
        key_status_label(&state, "device-r"),
        Some("Older Cypher: can't read encrypted chats")
    );
    assert_eq!(
        key_status_label(&state, "device-a"),
        Some("Reads encrypted chats")
    );
}

#[test]
fn an_unallowed_receive_only_device_needs_the_owner_until_put_off() {
    let file = vectors();
    let case = file["policy"]["readiness"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "the receive-only box isn't allowed: it doesn't count")
        .unwrap();
    let (mut state, readiness) = readiness_state(case);
    assert!(readiness.ready, "it doesn't block the default");
    let mut put_off = HashSet::new();
    let needs: Vec<&str> = device_key_needs(Some(&state), &put_off)
        .into_iter()
        .map(|d| d.device_id.as_str())
        .collect();
    assert_eq!(needs, ["device-r"]);
    assert_eq!(
        device_key_title(
            state
                .devices
                .iter()
                .find(|d| d.device_id == "device-r")
                .unwrap()
        ),
        "device-r can't read encrypted chats"
    );
    put_off.insert("device-r".to_string());
    assert!(device_key_needs(Some(&state), &put_off).is_empty());
    // Only a full-control key holder on the write path can allow it.
    put_off.clear();
    state.switch = "off".into();
    assert!(device_key_needs(Some(&state), &put_off).is_empty());
    state.switch = "manual".into();
    state.member = false;
    assert!(device_key_needs(Some(&state), &put_off).is_empty());
    assert!(device_key_needs(None, &put_off).is_empty());
}

#[test]
fn passphrases_follow_the_shared_normalisation_vectors() {
    let file = vectors();
    for case in file["recovery"]["passphrases"].as_array().unwrap() {
        let input = case["input"].as_str().unwrap();
        let normalized = case["normalized"].as_str().unwrap();
        let expect = if case["valid"].as_bool().unwrap() {
            PassphraseCheck::Ok
        } else {
            PassphraseCheck::TooShort
        };
        // Typed again in another form, it still matches once normalised.
        assert_eq!(
            check_new_passphrase(input, normalized),
            expect,
            "{}",
            case["name"]
        );
    }
    assert_eq!(check_new_passphrase("", ""), PassphraseCheck::Empty);
    assert_eq!(
        check_new_passphrase("correct horse battery staple", "correct horse battery"),
        PassphraseCheck::Mismatch
    );
    for check in [PassphraseCheck::Mismatch, PassphraseCheck::TooShort] {
        assert_eq!(
            passphrase_hint(check, ""),
            None,
            "no complaint before the second field is typed"
        );
    }
    let suggested = cypher_e2e::recovery::suggest();
    assert_eq!(
        check_new_passphrase(&suggested, &suggested),
        PassphraseCheck::Ok
    );
}

#[test]
fn every_refusal_in_the_vectors_reaches_the_owner_as_a_sentence() {
    use cypher_e2e::Refusal;
    // Every key-record refusal the engine can answer a Settings call with.
    let all = [
        Refusal::UnsupportedFormat,
        Refusal::BadSignature,
        Refusal::ChainBehind,
        Refusal::SignerNotMember,
        Refusal::SignerReceiveOnly,
        Refusal::CommitMismatch,
        Refusal::WrongRecipient,
        Refusal::EnvelopeOpenFailed,
        Refusal::NoEnvelope,
        Refusal::RingGap,
        Refusal::UnknownAccountKey,
        Refusal::WrongPassphrase,
        Refusal::PassphraseTooShort,
        Refusal::BadKdfParams,
    ];
    let file = vectors();
    for case in file["refusals"].as_array().unwrap() {
        let reason = case["reason"].as_str().unwrap();
        let refusal = all
            .iter()
            .find(|r| r.reason() == reason)
            .unwrap_or_else(|| panic!("{reason}: not a Settings refusal"));
        let text = cypher_engine::e2e::keyring::refusal_text(*refusal);
        assert!(
            text.ends_with('.') && text.chars().next().unwrap().is_uppercase(),
            "{reason}: {text}"
        );
    }
    // The page's own hint and the engine's refusal say it the same way.
    assert_eq!(
        passphrase_hint(PassphraseCheck::TooShort, "abc"),
        Some(cypher_engine::e2e::keyring::refusal_text(
            Refusal::PassphraseTooShort
        ))
    );
    assert_eq!(
        cypher_engine::e2e::keyring::refusal_text(Refusal::WrongPassphrase),
        "That passphrase doesn't open your keys."
    );
}

#[test]
fn the_canvas_follows_the_default_and_the_host() {
    let mine = Some("mac");
    // Switch off, or nothing set up: nothing to say, the engine decides.
    assert_eq!(
        new_chat_encryption(Some(&holding("off")), "mac", "Mac", mine, None),
        NewChatEncryption::Hidden
    );
    assert_eq!(
        new_chat_encryption(None, "mac", "Mac", mine, None),
        NewChatEncryption::Hidden
    );
    // A plaintext default with the write path on: the owner's switch.
    let state = holding("manual");
    let choice = new_chat_encryption(Some(&state), "mac", "Mac", mine, None);
    assert_eq!(choice, NewChatEncryption::Choice { on: false });
    assert_eq!(choice.create_param(), Some(false));
    let on = new_chat_encryption(Some(&state), "mac", "Mac", mine, Some(true));
    assert_eq!(on.create_param(), Some(true));
    assert_eq!(new_chat_line(&on).as_deref(), Some("End-to-end encrypted"));
    // The switch's line differs from the plaintext default only when on.
    assert_eq!(on.mark(), EncryptionBadge::Encrypted);
    assert_eq!(choice.mark(), EncryptionBadge::None);
    // A host that can't read gets no switch.
    assert_eq!(
        new_chat_encryption(Some(&state), "vps", "VPS", mine, Some(true)),
        NewChatEncryption::Hidden
    );
    // The default encrypts: the lock, and a host that can't read says so.
    let mut state = holding("auto");
    encrypted_policy(&mut state);
    state
        .devices
        .push(device("vps", DeviceKeyState::OlderCypher));
    let mode = new_chat_encryption(Some(&state), "mac", "Mac", mine, Some(false));
    assert_eq!(mode, NewChatEncryption::Encrypted);
    assert_eq!(mode.create_param(), Some(true));
    // ...and as the default, nothing to say (§15 Q15).
    assert_eq!(new_chat_line(&mode), None);
    assert_eq!(mode.mark(), EncryptionBadge::None);
    let mode = new_chat_encryption(Some(&state), "vps", "VPS", mine, None);
    assert_eq!(
        new_chat_line(&mode).as_deref(),
        Some("Not encrypted. VPS can't read encrypted chats yet.")
    );
    assert_eq!(mode.create_param(), Some(false));
    assert_eq!(mode.mark(), EncryptionBadge::Plaintext);
    // This device lost its key: it can't mint one.
    state.key_held = false;
    assert_eq!(
        new_chat_line(&new_chat_encryption(Some(&state), "mac", "Mac", mine, None)).as_deref(),
        Some("Not encrypted. This device can't read encrypted chats yet.")
    );
}

fn chat(mark: Option<EncryptionMark>) -> Chat {
    Chat {
        device_id: "mac".into(),
        encryption: mark,
        ..crate::test_fixtures::chat()
    }
}

#[test]
fn the_menu_offers_encrypt_then_cancel_and_nothing_once_it_is_moving() {
    let mine = Some("mac");
    let state = holding("manual");
    assert_eq!(
        menu_action(&chat(None), Some(&state), mine),
        Some(MenuAction::Encrypt)
    );
    for mark in [EncryptionMark::Requested, EncryptionMark::Converting] {
        assert_eq!(
            menu_action(&chat(Some(mark)), Some(&state), mine),
            Some(MenuAction::Cancel),
            "{mark:?}: cancel until the switch"
        );
    }
    for mark in [EncryptionMark::On, EncryptionMark::Other] {
        assert_eq!(menu_action(&chat(Some(mark)), Some(&state), mine), None);
    }
    // A host that can't read, or the switch off: not offered.
    let remote = Chat {
        device_id: "vps".into(),
        ..chat(None)
    };
    assert_eq!(menu_action(&remote, Some(&state), mine), None);
    assert_eq!(menu_action(&chat(None), Some(&holding("off")), mine), None);
}

#[test]
fn a_pending_request_says_so_honestly_and_a_locked_chat_waits_for_its_key() {
    assert_eq!(
        pending_line(&chat(Some(EncryptionMark::Requested)), "Studio").as_deref(),
        Some("Encryption requested. Studio encrypts it when it's online.")
    );
    assert_eq!(
        pending_line(&chat(Some(EncryptionMark::Converting)), "Studio").as_deref(),
        Some("Encrypting\u{2026}")
    );
    assert_eq!(
        pending_line(&chat(Some(EncryptionMark::On)), "Studio"),
        None
    );
    assert_eq!(pending_line(&chat(None), "Studio"), None);

    let on = chat(Some(EncryptionMark::On));
    let mut state = holding("manual");
    assert!(!locked_here(&on, Some(&state)));
    state.key_held = false;
    assert!(locked_here(&on, Some(&state)));
    assert!(!locked_here(&chat(None), Some(&state)));
    // Before the first key sync it can't tell yet.
    state.synced = false;
    assert!(!locked_here(&on, Some(&state)));
}

/// §15 Q15: a chat is marked only when it differs from the account's
/// default; every listing draws [`mark_glyph`] over the shared rule, and
/// the no-key notice stays whatever the default
/// (`protocol/vectors/encryption-marks-v1.json`).
#[test]
fn chat_marks_follow_the_shared_vectors() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../protocol/vectors/encryption-marks-v1.json"
    );
    let vectors: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    for case in vectors["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let state = case
            .get("state")
            .filter(|s| !s.is_null())
            .map(|s| EncryptionState {
                switch: s["switch"].as_str().unwrap().into(),
                key_held: s["keyHeld"].as_bool().unwrap(),
                synced: s["synced"].as_bool().unwrap(),
                policy: s["newChats"].as_str().map(|n| EncryptionPolicy {
                    new_chats: n.into(),
                    since: 1,
                    rev: 1,
                }),
                ..Default::default()
            });
        let mark = serde_json::from_value::<Option<EncryptionMark>>(case["chatEncryption"].clone())
            .unwrap();
        let chat = chat(mark);
        let glyph = mark_glyph(EncryptionBadge::for_chat(&chat, state.as_ref())).map(|g| g.0);
        let expected = match case["expect"]["mark"].as_str().unwrap() {
            "none" => None,
            "encrypted" => Some(crate::kit::icons::LOCK),
            "plaintext" => Some(crate::kit::icons::LOCK_OPEN),
            other => panic!("{name}: mark {other}"),
        };
        assert_eq!(glyph, expected, "{name}: glyph");
        assert_eq!(
            locked_here(&chat, state.as_ref()),
            case["expect"]["locked"].as_bool().unwrap(),
            "{name}: locked"
        );
    }
}

/// The tab's details say what an encrypted chat is under either default
/// (no mark says it once the default is encrypted), and a plaintext chat
/// only where it differs from the default.
#[test]
fn the_tab_explains_the_chat_where_no_mark_does() {
    let on = chat(Some(EncryptionMark::On));
    let plain = chat(None);
    let lock = lock_explanation("Studio");
    let plaintext_default = holding("manual");
    let mut encrypted_default = holding("auto");
    encrypted_policy(&mut encrypted_default);
    assert_eq!(
        tab_explanation(&on, Some(&plaintext_default), "Studio"),
        Some(lock.clone())
    );
    assert_eq!(
        tab_explanation(&on, Some(&encrypted_default), "Studio"),
        Some(lock)
    );
    assert_eq!(
        tab_explanation(&plain, Some(&plaintext_default), "Studio"),
        None
    );
    assert_eq!(tab_explanation(&plain, None, "Studio"), None);
    assert_eq!(
        tab_explanation(&plain, Some(&encrypted_default), "Studio").as_deref(),
        Some(PLAINTEXT_TIP)
    );
}

#[test]
fn the_confirmation_names_each_device_that_runs_an_older_cypher() {
    let mut state = holding("manual");
    state.devices.push(DeviceKeyStatus {
        name: None,
        ..device("ios-77aa0011", DeviceKeyState::OlderCypher)
    });
    let copy = encrypt_copy(EncryptTarget::Chat, "Studio", Some(&state));
    assert!(copy.starts_with("Its messages, title and preview will be stored"));
    assert!(copy.contains("Studio does the conversion; it can't be undone."));
    assert!(copy.contains(
        "An iPhone runs an older Cypher. It will show this as encrypted and keep its own old copy until it updates."
    ));
    let copy = encrypt_copy(EncryptTarget::Workspace, "Studio", None);
    assert!(copy.starts_with("Its chat, topics, plans and notes"));
    assert!(!copy.contains("older Cypher"));
}

#[test]
fn the_page_opens_on_the_stage_the_device_is_in() {
    let mut state = EncryptionState {
        switch: "off".into(),
        member: true,
        ..Default::default()
    };
    assert_eq!(stage(&state), Stage::Unavailable);
    state.switch = "manual".into();
    assert_eq!(stage(&state), Stage::Off);
    state.member = false;
    assert_eq!(stage(&state), Stage::OffNotMember);
    state.published_version = 1;
    assert_eq!(stage(&state), Stage::Locked);
    // Encryption already on keeps working with the switch off again.
    state.switch = "off".into();
    assert_eq!(stage(&state), Stage::Locked);
    assert!(
        status_line(Stage::Locked, Standing::Outside)
            .1
            .unwrap()
            .contains("Pair it in Devices")
    );
    assert!(
        status_line(Stage::Locked, Standing::FullControl)
            .1
            .unwrap()
            .contains("one of your devices shares it")
    );
    assert_eq!(
        status_line(Stage::Off, Standing::FullControl),
        ("Encryption is off", None)
    );
    state.key_held = true;
    assert_eq!(stage(&state), Stage::On);
    // A locked chat says what gets this device its key.
    assert_eq!(
        locked_body(Some(&holding("manual"))),
        (
            "Waiting for one of your devices to share the key.",
            LockedAction::Unlock
        )
    );
    // Outside the group it can't check the recovery record: pair first.
    assert_eq!(locked_body(None).1, LockedAction::Pair);
    assert_eq!(LockedAction::Pair.label(), "Pair this device");
}

/// A receive-only member is in the group (`member` means full control):
/// it is offered the passphrase, never "pair this device" (seen live,
/// step 5: a paired receive-only desktop was told to pair).
#[test]
fn a_receive_only_member_is_in_the_group_and_may_unlock() {
    let me = |state| DeviceKeyStatus {
        device_id: "me".into(),
        name: None,
        state,
        seen_at: None,
        blocks_default: false,
        is_self: true,
    };
    let mut state = EncryptionState {
        switch: "manual".into(),
        member: false,
        published_version: 1,
        synced: true,
        devices: vec![me(DeviceKeyState::ReceiveOnly)],
        ..Default::default()
    };
    assert_eq!(standing(&state), Standing::ReceiveOnly);
    assert_eq!(stage(&state), Stage::Locked);
    let (_, detail) = status_line(Stage::Locked, standing(&state));
    assert!(
        detail.unwrap().contains("recovery passphrase"),
        "{detail:?}"
    );
    assert!(!detail.unwrap().contains("Pair"));
    assert_eq!(locked_body(Some(&state)).1, LockedAction::Unlock);
    state.devices = vec![me(DeviceKeyState::NotInGroup)];
    assert_eq!(standing(&state), Standing::Outside);
    assert_eq!(locked_body(Some(&state)).1, LockedAction::Pair);
    state.devices.clear();
    assert_eq!(standing(&state), Standing::Outside);
    state.member = true;
    assert_eq!(standing(&state), Standing::FullControl);
}

#[test]
fn device_names_fall_back_to_what_the_id_says() {
    let unnamed = |id: &str| DeviceKeyStatus {
        name: None,
        ..device(id, DeviceKeyState::NotInGroup)
    };
    assert_eq!(device_name(&unnamed("ios-3fa94c21")), "An iPhone");
    assert_eq!(device_name(&unnamed("linux-box")), "A device");
    assert_eq!(
        blocker_line(&unnamed("ios-3fa94c21"), now()),
        "An iPhone isn't in your device group"
    );
    // A device outside the group, named by its registry row.
    let state = EncryptionState {
        devices: vec![unnamed("linux-box")],
        ..Default::default()
    };
    let registry = [cypher_proto::Device {
        id: "linux-box".into(),
        name: "Build box".into(),
        platform: "linux".into(),
        last_seen_at: None,
        created_at: None,
        version: None,
    }];
    assert_eq!(
        blocker_line(&with_registry_names(&state, &registry).devices[0], now()),
        "Build box isn't in your device group"
    );
    assert_eq!(
        lock_explanation("Studio"),
        "End-to-end encrypted. Cloudflare and the Cypher server can't read this chat. Studio and the model provider can."
    );
}
