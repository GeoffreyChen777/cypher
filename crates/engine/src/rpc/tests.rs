use super::files::tool_file_path;
use super::*;

/// Spot checks that the predicates derived from `cypher_rpc::methods::SPECS`
/// keep their routing meaning.
#[test]
fn routing_predicates_follow_the_method_specs() {
    assert!(!forwardable("NoSuchMethod"));
    assert!(!AuthRpc::handles("NoSuchMethod"));
    assert!(is_stream_method(methods::SUBSCRIBE_TERMINAL));
    assert!(is_stream_method(methods::PI_UPDATE_STATUS));
    // Streams answered only by the local engine are never proxied.
    assert!(!is_stream_method(methods::WATCH_CHATS));
    assert!(!is_stream_method(methods::AUTH_STATUS));
    assert!(!is_stream_method(methods::QUEUE_COMMAND));
    assert!(needs_credential_transport(methods::SAVE_PI_PROVIDER));
    assert!(needs_credential_transport(methods::COMPLETE_MCP_LOGIN));
    assert!(!needs_credential_transport(methods::LIST_MCP_SERVERS));
    assert!(AuthRpc::handles(methods::NOTIFICATION_ACTIVITY));
    assert!(!AuthRpc::handles(methods::ENGINE_INFO));
}

#[test]
fn engine_identity_is_not_forwardable() {
    assert!(!forwardable(methods::ENGINE_INFO));
    assert!(!forwardable(methods::ENGINE_READY));
    assert!(forwardable(methods::QUEUE_COMMAND));
    assert!(forwardable(methods::PI_SESSION_MODES));
    assert!(forwardable(methods::RETRY_COMMAND));
    assert!(forwardable(methods::DISMISS_COMMAND));
    assert!(!is_stream_method(methods::DISMISS_COMMAND));
    assert!(forwardable(methods::FAIL_UPLOADS));
    assert!(!is_stream_method(methods::FAIL_UPLOADS));
    assert!(forwardable(methods::WATCH_DOC_COMMANDS));
    assert!(is_stream_method(methods::WATCH_DOC_COMMANDS));
    assert!(forwardable(methods::WATCH_PLAN_BODY));
    assert!(is_stream_method(methods::WATCH_PLAN_BODY));
    assert!(forwardable(methods::SEARCH_FILES));
    assert!(forwardable(methods::SEARCH_GITHUB_ISSUES));
    assert!(forwardable(methods::GET_GITHUB_ISSUE));
    assert!(forwardable(methods::RESOLVE_GIT_REF));
    assert!(!is_stream_method(methods::RESOLVE_GIT_REF));
    assert!(!needs_credential_transport(methods::RESOLVE_GIT_REF));
    assert!(forwardable(methods::START_GITHUB_LOGIN));
    assert!(forwardable(methods::POLL_GITHUB_LOGIN));
    assert!(forwardable(methods::SIGN_OUT_GITHUB));
    assert!(forwardable(methods::LIST_CHAT_FILE_ROOTS));
    assert!(!is_stream_method(methods::LIST_CHAT_FILE_ROOTS));
    assert!(forwardable(methods::GRANT_CHAT_READ_ROOT));
    assert!(!is_stream_method(methods::GRANT_CHAT_READ_ROOT));
    assert!(!needs_credential_transport(methods::GRANT_CHAT_READ_ROOT));
    assert!(forwardable(methods::LIST_WORKSPACE_FILES));
    assert!(forwardable(methods::READ_WORKSPACE_FILE));
    assert!(forwardable(methods::WRITE_WORKSPACE_FILE));
    for method in [
        methods::READ_WORKSPACE_FILE_CHUNK,
        methods::CREATE_WORKSPACE_ENTRY,
        methods::WRITE_WORKSPACE_FILE_CHUNK,
        methods::MOVE_WORKSPACE_ENTRY,
        methods::COPY_WORKSPACE_ENTRY,
        methods::DELETE_WORKSPACE_ENTRY,
    ] {
        assert!(forwardable(method), "{method}");
    }
    assert!(forwardable(methods::GET_TITLE_MODEL_SETTINGS));
    assert!(forwardable(methods::SET_TITLE_MODEL_SETTINGS));
    assert!(forwardable(methods::GET_CONTEXT_RECOVERY_SETTINGS));
    assert!(forwardable(methods::SET_CONTEXT_RECOVERY_SETTINGS));
    assert!(forwardable(methods::GET_WEB_SEARCH_FALLBACK));
    assert!(forwardable(methods::SET_WEB_SEARCH_FALLBACK));
    assert!(forwardable(methods::GET_APPEND_SYSTEM_PROMPT));
    assert!(forwardable(methods::SET_APPEND_SYSTEM_PROMPT));
    assert!(forwardable(methods::FETCH_ALL));
    for method in [
        methods::DESKTOP_TOOL,
        methods::GET_COMPUTER_USE_SETTINGS,
        methods::SET_COMPUTER_USE_SETTINGS,
        methods::GET_COMPUTER_USE_STATUS,
        methods::OPEN_COMPUTER_USE_SYSTEM_SETTINGS,
        methods::STOP_DESKTOP_CONTROL,
        methods::PRESENT_DESKTOP_PAUSE_WINDOW,
    ] {
        assert!(!forwardable(method), "{method} must stay local-only");
        assert!(!is_stream_method(method), "{method}");
        assert!(!needs_credential_transport(method), "{method}");
    }
}

#[test]
fn tool_file_paths_keep_workspace_activity_only() {
    assert_eq!(
        tool_file_path(&ToolCall::EditFile {
            path: "src/main.rs".into(),
            old_string: None,
            new_string: None,
        }),
        Some("src/main.rs")
    );
    assert_eq!(
        tool_file_path(&ToolCall::Exec {
            command: "cargo test".into(),
        }),
        None
    );
}

#[test]
fn read_grant_dir_validation_rejects_broad_and_sensitive_roots() {
    use super::files::validate_read_grant_dir;
    use std::path::Path;

    let tmp = tempfile::tempdir().unwrap();
    let home = std::fs::canonicalize(tmp.path()).unwrap().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let wt_root = home.join(".cypher/worktrees");
    let wt_subdir = wt_root.join("demo/wt-1");
    let bot_own = home.join(".cypher/orgs/org1/user1/bots/bot-1");
    let other_bot = home.join(".cypher/orgs/org1/user1/bots/bot-2");
    let pictures = home.join("Pictures/shots");
    for dir in [&wt_subdir, &bot_own, &other_bot, &pictures] {
        std::fs::create_dir_all(dir).unwrap();
    }

    let rejected: Vec<std::path::PathBuf> = vec![
        Path::new("/").to_path_buf(),
        home.clone(),
        Path::new("/etc").to_path_buf(),
        Path::new("/etc/ssh").to_path_buf(),
        Path::new("/private/etc").to_path_buf(),
        Path::new("/private/etc/ssl").to_path_buf(),
        Path::new("/System").to_path_buf(),
        Path::new("/System/Library").to_path_buf(),
        Path::new("/var/db").to_path_buf(),
        Path::new("/var/db/dslocal").to_path_buf(),
        Path::new("/private/var/db").to_path_buf(),
        Path::new("/private/var/db/dslocal").to_path_buf(),
        Path::new("/Library/Keychains").to_path_buf(),
        Path::new("/Library/Keychains/sub").to_path_buf(),
        home.join("Library/Keychains"),
        home.join("Library/Keychains/sub"),
        home.join(".ssh"),
        home.join(".ssh/sub"),
        home.join(".gnupg"),
        home.join(".gnupg/private-keys-v1.d"),
        home.join(".aws"),
        home.join(".aws/sso"),
        home.join(".kube"),
        home.join(".kube/cache"),
        home.join(".cypher"),
        home.join(".cypher/worktrees"),
        home.join(".cypher/orgs/org1/user1"),
        home.join(".cypher/pi-runtime/agent"),
        other_bot.clone(),
        // Built-in sensitive dirs matched via permissions.rs DEFAULT_SENSITIVE
        home.join(".config/gh"),
        home.join(".config/gcloud"),
        home.join(".password-store"),
        home.join("Library/Cookies"),
        // Git metadata dir
        pictures.join(".git"),
    ];

    for dir in &rejected {
        let err = validate_read_grant_dir(dir, &home, Some(&bot_own), Some(&wt_root))
            .expect_err(&format!("expected rejection for {}", dir.display()));
        assert!(!err.is_empty(), "empty error for {}", dir.display());
    }

    // Allowed: ordinary folders, worktree subdirs strictly inside ~/.cypher/worktrees,
    // and the workspace's own folder (only when passed as workspace_own_dir).
    assert!(validate_read_grant_dir(&pictures, &home, None, Some(&wt_root)).is_ok());
    assert!(validate_read_grant_dir(&wt_subdir, &home, None, Some(&wt_root)).is_ok());
    assert!(validate_read_grant_dir(&bot_own, &home, Some(&bot_own), Some(&wt_root)).is_ok());
    assert!(
        validate_read_grant_dir(
            &bot_own.join("assets"),
            &home,
            Some(&bot_own),
            Some(&wt_root)
        )
        .is_ok()
    );
    assert!(
        validate_read_grant_dir(&bot_own, &home, None, Some(&wt_root)).is_err(),
        "another chat cannot grant a workspace's private folder under ~/.cypher"
    );
}
