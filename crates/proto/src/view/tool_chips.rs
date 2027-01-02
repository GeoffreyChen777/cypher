//! Tool summaries (pure): chip labels and tool-group summaries.

/// Collapse model-generated text onto ONE line for single-line surfaces (tool
/// chips, titles, previews): newlines, tabs and runs of whitespace become
/// single spaces, trimmed.
///
/// Both viewports need this for the same reason from opposite directions — gpui
/// breaks on a literal `\n` before its ellipsis logic, and a terminal cell grid
/// would take an embedded newline as a cursor move.
pub fn single_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("{n} {one}")
    } else {
        format!("{n} {many}")
    }
}

/// Pi's `codemode` tool: instead of calling tools one at a time, the model
/// writes a JavaScript script that calls them (`await tools.read({…})`). Pi
/// runs each call the script makes as a tool call of its own, with the id
/// `{script call id}/{n}`, so a viewport can list those calls under the
/// script that made them.
pub const CODEMODE_TOOL: &str = "codemode";

/// Pi's `tool_search`: finds tools the model was not shown up front (MCP
/// tools with `deferred` exposure) and loads the matches.
pub const TOOL_SEARCH_TOOL: &str = "tool_search";

/// The script of a `codemode` call, when the transcript kept it.
pub fn codemode_script(call: &crate::ToolCall) -> Option<&str> {
    match call {
        crate::ToolCall::Unknown { name, input } if name == CODEMODE_TOOL => {
            input.as_ref()?.get("code")?.as_str()
        }
        _ => None,
    }
}

/// The tool part of a Pi MCP tool name (`mcp__{server}__{tool}`). A script
/// names tools by identifier, which only carries Pi's sanitized server
/// (`mvp-lab` reads `mvp_lab`); the nested MCP chips under the script name
/// the server as configured, so the summary leaves it to them.
fn mcp_tool_label(name: &str) -> Option<String> {
    let (server, tool) = name.strip_prefix("mcp__")?.split_once("__")?;
    (!server.is_empty() && !tool.is_empty()).then(|| tool.to_owned())
}

fn is_js_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

/// The tools a script calls, in order of first use: `tools.read(…)` and
/// `tools["read"](…)`, an MCP tool by its tool name. Read off the source, so
/// a call the script only makes on some branch is listed too — this names
/// what the script is about, the nested chips under it say what actually ran.
pub(crate) fn script_tools(code: &str) -> Vec<String> {
    let bytes = code.as_bytes();
    let mut names: Vec<String> = Vec::new();
    let mut from = 0;
    while let Some(at) = code[from..].find("tools") {
        let start = from + at;
        let end = start + "tools".len();
        from = end;
        // `ALL_TOOLS`, `myTools.x` and `x.tools.y` are not the global.
        if start > 0 && (is_js_ident(bytes[start - 1]) || bytes[start - 1] == b'.') {
            continue;
        }
        let rest = &code[end..];
        let name = if let Some(after) = rest.strip_prefix('.') {
            &after[..after.bytes().take_while(|b| is_js_ident(*b)).count()]
        } else if let Some(after) = rest.strip_prefix('[') {
            match after.chars().next() {
                Some(quote @ ('"' | '\'' | '`')) => {
                    let inner = &after[1..];
                    inner.find(quote).map_or("", |len| &inner[..len])
                }
                _ => "",
            }
        } else {
            ""
        };
        if name.is_empty() {
            continue;
        }
        let shown = mcp_tool_label(name).unwrap_or_else(|| name.to_owned());
        if !names.contains(&shown) {
            names.push(shown);
        }
    }
    names
}

/// Decode a JS string literal (`"..."`, `'...'`, or `` `...` ``) starting at
/// `start` (the opening quote). Returns `(decoded, next_pos, has_interpolation)`,
/// where `has_interpolation` is true when a backtick template contains an
/// unescaped `${`.
fn parse_js_string(code: &str, start: usize) -> Option<(String, usize, bool)> {
    let bytes = code.as_bytes();
    let quote = *bytes.get(start)?;
    if !matches!(quote, b'"' | b'\'' | b'`') {
        return None;
    }
    let mut i = start + 1;
    let mut out = String::new();
    let mut has_interpolation = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == quote {
            return Some((out, i + 1, has_interpolation));
        }
        if b == b'\\' {
            i += 1;
            let escaped = code[i..].chars().next()?;
            i += escaped.len_utf8();
            match escaped {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                '\'' => out.push('\''),
                '`' => out.push('`'),
                '$' => out.push('$'),
                '\n' => {}
                '\r' => {
                    if bytes.get(i) == Some(&b'\n') {
                        i += 1;
                    }
                }
                other => out.push(other),
            }
            continue;
        }
        if quote == b'`' && b == b'$' && bytes.get(i + 1) == Some(&b'{') {
            has_interpolation = true;
            i += 2;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                match bytes[i] {
                    b'{' => {
                        depth += 1;
                        i += 1;
                    }
                    b'}' => {
                        depth -= 1;
                        i += 1;
                    }
                    b'"' | b'\'' | b'`' => {
                        let (_, next, _) = parse_js_string(code, i)?;
                        i = next;
                    }
                    _ => {
                        let ch = code[i..].chars().next()?;
                        i += ch.len_utf8();
                    }
                }
            }
            continue;
        }
        let ch = code[i..].chars().next()?;
        out.push(ch);
        i += ch.len_utf8();
    }
    None
}

fn parse_colon_command_value(code: &str, mut i: usize) -> Option<String> {
    let bytes = code.as_bytes();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if bytes.get(i) != Some(&b':') {
        return None;
    }
    i += 1;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    let (decoded, _, has_interpolation) = parse_js_string(code, i)?;
    if has_interpolation {
        return None;
    }
    let first_line = decoded
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let collapsed = single_line(first_line);
    (!collapsed.is_empty()).then_some(collapsed)
}

fn extract_command_prop(code: &str, mut i: usize) -> Option<String> {
    let bytes = code.as_bytes();
    let mut paren_depth = 1usize;
    let mut brace_depth = 0usize;
    let mut expect_key = false;
    while i < bytes.len() && paren_depth > 0 {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        match b {
            b'(' => {
                paren_depth += 1;
                expect_key = false;
                i += 1;
            }
            b')' => {
                paren_depth -= 1;
                expect_key = false;
                i += 1;
            }
            b'{' => {
                brace_depth += 1;
                expect_key = brace_depth == 1;
                i += 1;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                expect_key = false;
                i += 1;
            }
            b',' => {
                if brace_depth == 1 {
                    expect_key = true;
                }
                i += 1;
            }
            b'"' | b'\'' | b'`' => {
                let was_expect_key = expect_key;
                expect_key = false;
                let (text, next, _) = parse_js_string(code, i)?;
                i = next;
                if brace_depth == 1
                    && was_expect_key
                    && b != b'`'
                    && text == "command"
                    && let Some(cmd) = parse_colon_command_value(code, i)
                {
                    return Some(cmd);
                }
            }
            _ if is_js_ident(b) => {
                let was_expect_key = expect_key;
                expect_key = false;
                let start = i;
                while i < bytes.len() && is_js_ident(bytes[i]) {
                    i += 1;
                }
                if brace_depth == 1
                    && was_expect_key
                    && &code[start..i] == "command"
                    && let Some(cmd) = parse_colon_command_value(code, i)
                {
                    return Some(cmd);
                }
            }
            _ => {
                expect_key = false;
                let ch = code[i..].chars().next()?;
                i += ch.len_utf8();
            }
        }
    }
    None
}

/// Extract the first literal `command:` property inside a `tools.bash(...)` or
/// `tools["bash"](...)` call, collapsing its first non-empty line via
/// [`single_line`]. Backtick template strings with `${` interpolation are skipped.
fn extract_bash_command(code: &str) -> Option<String> {
    let bytes = code.as_bytes();
    let mut from = 0;
    while let Some(at) = code[from..].find("tools") {
        let start = from + at;
        let end = start + "tools".len();
        from = end;
        if start > 0 && (is_js_ident(bytes[start - 1]) || bytes[start - 1] == b'.') {
            continue;
        }
        let after_bash = if code[end..].starts_with(".bash") {
            let pos = end + ".bash".len();
            if bytes.get(pos).is_some_and(|b| is_js_ident(*b)) {
                continue;
            }
            pos
        } else if let Some(rest) = code[end..].strip_prefix('[') {
            let quote = match rest.as_bytes().first().copied() {
                Some(q @ (b'"' | b'\'' | b'`')) => q,
                _ => continue,
            };
            let after_quote = &rest[1..];
            let Some(after_name) = after_quote.strip_prefix("bash") else {
                continue;
            };
            if after_name.as_bytes().first() != Some(&quote)
                || after_name.as_bytes().get(1) != Some(&b']')
            {
                continue;
            }
            end + 1 + 1 + "bash".len() + 2
        } else {
            continue;
        };

        let mut i = after_bash;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) != Some(&b'(') {
            continue;
        }
        i += 1;

        if let Some(cmd) = extract_command_prop(code, i) {
            return Some(cmd);
        }
    }
    None
}

/// A script chip's one-line detail:
/// 1. a leading descriptive `//` comment (skipping blank lines and `// @options:`),
/// 2. the literal `command:` of a single-`bash` script,
/// 3. the tools the script calls (`"read, bash"`),
/// 4. else the first non-options line of code.
fn script_summary(code: &str) -> String {
    let first_line = code
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("// @options:"));
    if let Some(line) = first_line
        && line.starts_with("//")
    {
        let comment = single_line(line.trim_start_matches('/'));
        if !comment.is_empty() {
            return comment;
        }
    }
    let tools = script_tools(code);
    if tools.len() == 1
        && tools[0] == "bash"
        && let Some(command) = extract_bash_command(code)
    {
        return command;
    }
    if !tools.is_empty() {
        return tools.join(", ");
    }
    first_line.map(single_line).unwrap_or_default()
}

/// An agent bot's own tools (`crate::BOT_TOOLS`, `BOT_WORK_TOOLS`,
/// `BOT_SCHEDULE_TOOLS`, `BOT_ACTIVITY_TOOLS`, `BOT_SHORTCUT_TOOLS`, `BOT_NETWORK_TOOLS`,
/// `BOT_DECISION_TOOLS` and a topic's close pass's `finish_topic`) and the
/// memory tools every run gets (`crate::MEMORY_TOOLS`), by what they do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotToolKind {
    ListProjects,
    ListSessions,
    SessionActivity,
    SearchSessions,
    ReadSession,
    ProjectGit,
    ProposePlan,
    DelegateWork,
    ListWork,
    GetWork,
    StopWork,
    CreateWorktree,
    StartSession,
    WaitForSession,
    AnswerSession,
    SteerSession,
    StopSession,
    UpdateStep,
    FinishWork,
    ListRoutines,
    SaveRoutine,
    RunRoutine,
    DeleteRoutine,
    SaveProjectTask,
    ListActivity,
    ListShortcuts,
    SaveShortcut,
    DeleteShortcut,
    ListConnections,
    AskBot,
    /// The owner's decisions (docs/design/workspace-segments.md §6).
    RecordDecision,
    ListDecisions,
    /// A topic's close pass ends with its title and summary (§7.4).
    FinishTopic,
    /// `memory` by its command: `view`, `search`, `create`, `str_replace`
    /// and `insert`, `delete`, `rename`; `Memory` while the command is not
    /// known yet (still streaming) or is one this build does not name.
    ReadMemory,
    SearchMemory,
    CreateMemory,
    UpdateMemory,
    DeleteMemory,
    RenameMemory,
    Memory,
    SearchHistory,
    ReadHistory,
}

impl BotToolKind {
    /// Whether the call acted (started, steered, stopped, wrote) rather than
    /// read.
    pub fn acts(self) -> bool {
        !matches!(
            self,
            Self::ListProjects
                | Self::ListSessions
                | Self::SessionActivity
                | Self::SearchSessions
                | Self::ReadSession
                | Self::ProjectGit
                | Self::ListWork
                | Self::GetWork
                | Self::ListRoutines
                | Self::ListActivity
                | Self::ListShortcuts
                | Self::ListConnections
                | Self::ListDecisions
                | Self::ReadMemory
                | Self::SearchMemory
                | Self::Memory
                | Self::SearchHistory
                | Self::ReadHistory
        )
    }
}

/// The bot tool a call is, when it is one.
pub fn bot_tool_kind(call: &crate::ToolCall) -> Option<BotToolKind> {
    let crate::ToolCall::Unknown { name, input } = call else {
        return None;
    };
    // Cypher's own MCP prefix names the same tool; another server's does not.
    let (name, _, via_mcp) = super::split_tool_name(name);
    if via_mcp {
        return None;
    }
    Some(match name {
        "list_projects" => BotToolKind::ListProjects,
        "list_sessions" => BotToolKind::ListSessions,
        "session_activity" => BotToolKind::SessionActivity,
        "search_sessions" => BotToolKind::SearchSessions,
        "read_session" => BotToolKind::ReadSession,
        "project_git" => BotToolKind::ProjectGit,
        "propose_plan" => BotToolKind::ProposePlan,
        "delegate_work" => BotToolKind::DelegateWork,
        "list_work" => BotToolKind::ListWork,
        "get_work" => BotToolKind::GetWork,
        "stop_work" => BotToolKind::StopWork,
        "create_worktree" => BotToolKind::CreateWorktree,
        "start_session" => BotToolKind::StartSession,
        "wait_for_session" => BotToolKind::WaitForSession,
        "answer_session" => BotToolKind::AnswerSession,
        "steer_session" => BotToolKind::SteerSession,
        "stop_session" => BotToolKind::StopSession,
        "update_step" => BotToolKind::UpdateStep,
        "finish_work" => BotToolKind::FinishWork,
        // `list_schedule` is its name before routines were one kind.
        "list_routines" | "list_schedule" => BotToolKind::ListRoutines,
        "save_routine" => BotToolKind::SaveRoutine,
        "run_routine" => BotToolKind::RunRoutine,
        "delete_routine" => BotToolKind::DeleteRoutine,
        "list_activity" => BotToolKind::ListActivity,
        "save_project_task" => BotToolKind::SaveProjectTask,
        "list_shortcuts" => BotToolKind::ListShortcuts,
        "save_shortcut" => BotToolKind::SaveShortcut,
        "delete_shortcut" => BotToolKind::DeleteShortcut,
        "list_connections" => BotToolKind::ListConnections,
        "ask_bot" => BotToolKind::AskBot,
        "record_decision" => BotToolKind::RecordDecision,
        "list_decisions" => BotToolKind::ListDecisions,
        "finish_topic" => BotToolKind::FinishTopic,
        "memory" => match input
            .as_ref()
            .and_then(|input| input.get("command"))
            .and_then(serde_json::Value::as_str)
        {
            Some("view") => BotToolKind::ReadMemory,
            Some("search") => BotToolKind::SearchMemory,
            Some("create") => BotToolKind::CreateMemory,
            Some("str_replace" | "insert") => BotToolKind::UpdateMemory,
            Some("delete") => BotToolKind::DeleteMemory,
            Some("rename") => BotToolKind::RenameMemory,
            _ => BotToolKind::Memory,
        },
        "search_history" => BotToolKind::SearchHistory,
        "read_history" => BotToolKind::ReadHistory,
        _ => return None,
    })
}

/// A bot tool chip's detail (its label is the catalogue's): `"invoice" in
/// Billing`. A read names the session by id; viewports that know the title
/// show that instead.
fn bot_chip_detail(kind: BotToolKind, input: Option<&serde_json::Value>) -> String {
    let arg = |key: &str| {
        input
            .and_then(|input| input.get(key))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let in_project = |text: String| match arg("project") {
        Some(project) if text.is_empty() => format!("in {project}"),
        Some(project) => format!("{text} in {project}"),
        None => text,
    };
    let quoted = |key: &str| arg(key).map(|q| format!("\"{q}\"")).unwrap_or_default();
    // A memory path names its file: `/project/testing.md` reads as
    // `testing.md`.
    let file = |key: &str| {
        arg(key)
            .map(|path| {
                let path = path.trim_end_matches('/');
                path.rsplit('/').next().unwrap_or(path).to_string()
            })
            .unwrap_or_default()
    };
    let since_hours = input
        .and_then(|input| input.get("since_hours"))
        .and_then(serde_json::Value::as_f64)
        .filter(|h| h.is_finite() && *h > 0.0);
    let last = |hours: f64| {
        if hours >= 48.0 && hours % 24.0 == 0.0 {
            format!("last {}d", (hours / 24.0) as u64)
        } else {
            format!("last {}h", hours.ceil() as u64)
        }
    };
    match kind {
        BotToolKind::ListProjects => String::new(),
        BotToolKind::ListSessions => {
            let mut filters: Vec<String> = Vec::new();
            if arg("status").as_deref() == Some("active") {
                filters.push("active".into());
            }
            if let Some(hours) = since_hours {
                filters.push(last(hours));
            }
            let filters = if filters.is_empty() && arg("project").is_none() {
                "all".to_string()
            } else {
                filters.join(", ")
            };
            in_project(filters)
        }
        BotToolKind::SearchSessions => in_project(quoted("query")),
        BotToolKind::SessionActivity => {
            // The tool's default window is a day.
            in_project(last(since_hours.unwrap_or(24.0).min(336.0)))
        }
        BotToolKind::ReadSession => arg("session_id").unwrap_or_default(),
        BotToolKind::ProjectGit => arg("project").unwrap_or_default(),
        BotToolKind::ProposePlan => arg("title").unwrap_or_default(),
        BotToolKind::DelegateWork => in_project(arg("title").unwrap_or_default()),
        BotToolKind::ListWork => String::new(),
        BotToolKind::GetWork => arg("work_id").unwrap_or_default(),
        BotToolKind::StopWork => String::new(),
        BotToolKind::CreateWorktree => in_project(arg("branch").unwrap_or_default()),
        BotToolKind::StartSession => in_project(arg("title").unwrap_or_default()),
        BotToolKind::WaitForSession => arg("session_id").unwrap_or_default(),
        BotToolKind::AnswerSession => arg("session_id").unwrap_or_default(),
        BotToolKind::SteerSession => arg("session_id").unwrap_or_default(),
        BotToolKind::StopSession => arg("session_id").unwrap_or_default(),
        BotToolKind::UpdateStep => arg("step").unwrap_or_default(),
        BotToolKind::FinishWork => arg("outcome").unwrap_or_default(),
        BotToolKind::ListRoutines => String::new(),
        BotToolKind::SaveRoutine => arg("name").unwrap_or_default(),
        BotToolKind::RunRoutine => String::new(),
        BotToolKind::DeleteRoutine => String::new(),
        BotToolKind::ListActivity => String::new(),
        BotToolKind::SaveProjectTask => in_project(arg("name").unwrap_or_default()),
        BotToolKind::ListShortcuts => String::new(),
        BotToolKind::SaveShortcut => arg("label").unwrap_or_default(),
        BotToolKind::DeleteShortcut => String::new(),
        BotToolKind::ListConnections => String::new(),
        BotToolKind::AskBot => arg("bot").unwrap_or_default(),
        BotToolKind::RecordDecision => arg("decision").unwrap_or_default(),
        BotToolKind::ListDecisions => quoted("query"),
        BotToolKind::FinishTopic => arg("title").unwrap_or_default(),
        BotToolKind::ReadMemory => file("path"),
        BotToolKind::SearchMemory => quoted("query"),
        BotToolKind::CreateMemory => file("path"),
        BotToolKind::UpdateMemory => file("path"),
        BotToolKind::DeleteMemory => file("path"),
        BotToolKind::RenameMemory => match (file("old_path"), file("new_path")) {
            (old, new) if old.is_empty() || new.is_empty() => format!("{old}{new}"),
            (old, new) => format!("{old} → {new}"),
        },
        BotToolKind::Memory => file("path"),
        BotToolKind::SearchHistory => quoted("query"),
        BotToolKind::ReadHistory => String::new(),
    }
}

/// Computer Use v1 desktop tools (`crate::ALL_COMPUTER_USE_TOOLS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopToolKind {
    Windows,
    InspectUi,
    Screenshot,
    Act,
    Run,
}

impl DesktopToolKind {
    /// Whether the call can mutate desktop state (or change window focus)
    /// rather than purely observe.
    pub fn mutates(self, input: Option<&serde_json::Value>) -> bool {
        match self {
            Self::Windows => input
                .and_then(|v| v.get("action"))
                .and_then(serde_json::Value::as_str)
                .is_some_and(|a| {
                    a.eq_ignore_ascii_case("focus")
                        || a.eq_ignore_ascii_case("open_app")
                        || matches!(a, "open_browser" | "close_browser")
                        || a.eq_ignore_ascii_case("open")
                }),
            Self::InspectUi | Self::Screenshot => false,
            Self::Act | Self::Run => true,
        }
    }
}

/// The Computer Use v1 desktop tool a call is, when it is one.
pub fn desktop_tool_kind(call: &crate::ToolCall) -> Option<DesktopToolKind> {
    let crate::ToolCall::Unknown { name, .. } = call else {
        return None;
    };
    let (name, _, via_mcp) = super::split_tool_name(name);
    if via_mcp {
        return None;
    }
    Some(match name {
        "desktop_windows" => DesktopToolKind::Windows,
        "desktop_inspect_ui" => DesktopToolKind::InspectUi,
        "desktop_screenshot" => DesktopToolKind::Screenshot,
        "desktop_act" => DesktopToolKind::Act,
        "desktop_run" => DesktopToolKind::Run,
        _ => return None,
    })
}

/// Privacy-safe one-line detail for Computer Use v1 tool chips (never includes
/// typed text, raw AX values, or screenshot payloads).
fn desktop_chip_detail(kind: DesktopToolKind, input: Option<&serde_json::Value>) -> String {
    let num = |keys: &[&str]| -> Option<u64> {
        let input = input?;
        keys.iter().find_map(|key| input.get(*key)?.as_u64())
    };
    let text = |key: &str| -> Option<&str> {
        input?
            .get(key)?
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    match kind {
        DesktopToolKind::Windows => {
            let action = text("action");
            let window_id = num(&["windowId", "window_id"]);
            match (action, window_id) {
                (Some(act), Some(id)) if act.eq_ignore_ascii_case("focus") => {
                    format!("focus #{id}")
                }
                (Some(act), _) if act.eq_ignore_ascii_case("focus") => "focus".to_string(),
                (Some(act), _) if act.eq_ignore_ascii_case("list") => "list".to_string(),
                (Some("open_app" | "open"), _) => "open_app".into(),
                (Some("open_browser"), _) => "Open isolated Chrome".into(),
                (Some("observe_browser"), _) => "Observe isolated Chrome".into(),
                (Some("close_browser"), _) => "Close isolated Chrome".into(),
                (Some(_), _) => "windows".into(),
                (None, Some(id)) => format!("window #{id}"),
                (None, None) => String::new(),
            }
        }
        DesktopToolKind::InspectUi => num(&["windowId", "window_id"])
            .map(|id| format!("window #{id}"))
            .unwrap_or_default(),
        DesktopToolKind::Screenshot => {
            if let Some(id) = num(&["windowId", "window_id"]) {
                format!("window #{id}")
            } else if let Some(id) = num(&["displayId", "display_id"]) {
                format!("display #{id}")
            } else {
                String::new()
            }
        }
        DesktopToolKind::Act => {
            let Some(input) = input else {
                return String::new();
            };
            if let Some(actions) = input.get("actions").and_then(serde_json::Value::as_array) {
                if actions.is_empty() {
                    return String::new();
                }
                if actions.len() == 1 {
                    return action_kind_label(&actions[0]).unwrap_or_else(|| "1 action".into());
                }
                return plural(actions.len(), "action", "actions");
            }
            if let Some(action) = input.get("action")
                && let Some(label) = action_kind_label(action)
            {
                return label;
            }
            String::new()
        }
        DesktopToolKind::Run => "Delegated task".to_string(),
    }
}

fn action_kind_label(value: &serde_json::Value) -> Option<String> {
    let raw = match value {
        serde_json::Value::String(s) => s.as_str(),
        serde_json::Value::Object(map) => map.get("type")?.as_str()?,
        _ => return None,
    };
    let trimmed = raw.trim();
    super::desktop_action_name(trimmed).map(str::to_owned)
}

/// Per-kind chip label + one-line detail. Labels match zeron's `describeTool`
/// (tool-chip.tsx) exactly, so the two viewports name a tool identically.
pub fn tool_chip_content(call: &crate::ToolCall) -> (&'static str, String) {
    let (label, detail) = tool_chip_content_raw(call);
    (label, single_line(&detail))
}

/// Whether a tool call's chip parameter is code, a shell command, a file path,
/// a search pattern, a URL, or a `codemode` script — rendered in monospace so
/// tool actions separate visually from prose thoughts.
pub fn tool_param_is_code(call: &crate::ToolCall) -> bool {
    use crate::ToolCall;
    if bot_tool_kind(call).is_some() {
        return false;
    }
    match call {
        ToolCall::Exec { .. }
        | ToolCall::ReadFile { .. }
        | ToolCall::WriteFile { .. }
        | ToolCall::EditFile { .. }
        | ToolCall::ApplyPatch { .. }
        | ToolCall::Search { .. }
        | ToolCall::Glob { .. }
        | ToolCall::WebFetch { .. } => true,
        ToolCall::Unknown { name, .. } if name == CODEMODE_TOOL => true,
        ToolCall::WebSearch { .. }
        | ToolCall::Todo { .. }
        | ToolCall::Mcp { .. }
        | ToolCall::Unknown { .. } => false,
    }
}

fn tool_chip_content_raw(call: &crate::ToolCall) -> (&'static str, String) {
    use crate::ToolCall;
    let display = super::tool_display(call);
    let label = display.label;
    if let (Some(kind), ToolCall::Unknown { input, .. }) = (bot_tool_kind(call), call) {
        return (label, bot_chip_detail(kind, input.as_ref()));
    }
    if let (Some(kind), ToolCall::Unknown { input, .. }) = (desktop_tool_kind(call), call) {
        return (label, desktop_chip_detail(kind, input.as_ref()));
    }
    let detail = match call {
        ToolCall::Exec { command } => command.clone(),
        ToolCall::ReadFile { path } => path.clone(),
        ToolCall::WriteFile { path, .. } => path.clone(),
        ToolCall::EditFile { path, .. } => path.clone(),
        ToolCall::ApplyPatch { path } => path.clone().unwrap_or_else(|| "workspace".into()),
        ToolCall::Search { pattern, path } => match path {
            Some(path) => format!("{pattern} in {path}"),
            None => pattern.clone(),
        },
        ToolCall::Glob { pattern } => pattern.clone(),
        ToolCall::WebFetch { url, .. } => url.clone(),
        ToolCall::WebSearch { query } => query.clone(),
        ToolCall::Todo { items } => super::todo_chip_text(items),
        ToolCall::Unknown { name, .. } if name == CODEMODE_TOOL => codemode_script(call)
            .map(script_summary)
            .unwrap_or_default(),
        ToolCall::Mcp { .. } | ToolCall::Unknown { .. } => super::catalogue_detail(call, &display),
    };
    (label, detail)
}

/// The privacy-safe info a subagent panel needs from a doc tool part's call
/// (the pi `subagent` tool, `extensions/subagents`): agent name, task text
/// (≤500 chars after the doc-side sanitize), and whether it was launched
/// async. `None` for any other call, or a subagent call with no agent.
///
/// Shared by the transcript chip (`tool_chip_content`) and the session-level
/// subagent panel (`cypher-ui::subagents`), so both surfaces read the same
/// fields from the same source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentCallInfo {
    pub agent: String,
    pub task: String,
    pub is_async: bool,
}

pub fn subagent_call_info(call: &crate::ToolCall) -> Option<SubagentCallInfo> {
    let crate::ToolCall::Unknown { name, input } = call else {
        return None;
    };
    if name != "subagent" {
        return None;
    }
    let args = input.as_ref().and_then(serde_json::Value::as_object)?;
    let agent = args.get("agent").and_then(serde_json::Value::as_str)?;
    Some(SubagentCallInfo {
        agent: agent.to_owned(),
        task: args
            .get("task")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        is_async: args
            .get("async")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
    })
}

/// The ToolGroup summary line — "Ran 3 commands · edited 2 files".
///
/// Takes `(call, is_error)` pairs so each viewport can keep its own row model;
/// the summary itself is one implementation for both.
pub fn tool_group_summary(tools: &[(crate::ToolCall, bool)]) -> String {
    work_summary(tools, 0)
}

/// The summary of a run of work that mixed tool calls with thinking — the
/// tool group's line with the thoughts counted before any failures:
/// "Ran 3 commands · 2 thoughts · 1 failed".
pub fn work_summary(tools: &[(crate::ToolCall, bool)], thoughts: usize) -> String {
    let failed = tools.iter().filter(|(_, is_error)| *is_error).count();
    let mut segments = kind_segments(tools.iter().map(|(call, _)| call));
    if segments.is_empty() {
        segments.push(plural(tools.len(), "tool", "tools"));
    }
    if thoughts > 0 {
        segments.push(plural(thoughts, "thought", "thoughts"));
    }
    if failed > 0 {
        segments.push(format!("{failed} failed"));
    }
    capitalize_joined(&segments)
}

/// Per-group call counts, honouring `distinctBy: "path"` (a file edited twice
/// is one edited file).
pub(super) fn group_counts<'a>(
    calls: impl Iterator<Item = &'a crate::ToolCall>,
) -> std::collections::HashMap<&'static str, usize> {
    use crate::ToolCall;
    let mut counts: std::collections::HashMap<&'static str, usize> = Default::default();
    // Groups that count distinct paths (`distinctBy: "path"`): a file edited
    // twice is one edited file.
    let mut seen: Vec<(&str, &str)> = Vec::new();
    for call in calls {
        let group = super::tool_display(call).group;
        let path = match call {
            ToolCall::WriteFile { path, .. } | ToolCall::EditFile { path, .. } => {
                Some(path.as_str())
            }
            ToolCall::ApplyPatch { path } => path.as_deref(),
            _ => None,
        };
        if let Some(path) = path
            && super::group_row(group).and_then(|g| g.distinct_by.as_deref()) == Some("path")
        {
            if seen.contains(&(group, path)) {
                continue;
            }
            seen.push((group, path));
        }
        *counts.entry(group).or_default() += 1;
    }
    counts
}

/// The segments a run's calls make under their tool catalogue groups, in the
/// catalogue's order ("ran 3 commands", "edited 2 files").
pub(super) fn kind_segments<'a>(calls: impl Iterator<Item = &'a crate::ToolCall>) -> Vec<String> {
    super::group_segments(&group_counts(calls))
}

/// Segments joined with " · ", the first letter capitalised (zeron's style).
pub(super) fn capitalize_joined(segments: &[String]) -> String {
    let mut summary = segments.join(" · ");
    // Capitalize the first segment only (zeron's style).
    if let Some(first) = summary.chars().next() {
        let upper: String = first.to_uppercase().collect();
        summary.replace_range(0..first.len_utf8(), &upper);
    }
    summary
}

/// Whether a tool call resolves to the `wait` catalogue row (bare `wait`,
/// `mcp__cypher__wait`, `mcp_cypher_wait`, or `mcp_cypher-antigravity_cypher_wait`).
pub fn is_wait_tool(call: &crate::ToolCall) -> bool {
    super::tool_display(call).row == Some("wait")
}

fn is_valid_wait_duration_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 24
        && token
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b's' | b'm' | b'h' | b' '))
}

/// Compact, privacy-safe right-hand live progress text for an in-flight `wait`
/// chip:
/// - command/pid mode: `Waiting · <label> · <elapsed> (check #<N>)` → `"<elapsed> · check #<N>"`
/// - duration mode: `Waiting · <label> · <elapsed> / <total>` → `"<elapsed> / <total>"`
///
/// Arbitrary output lines (which follow on subsequent lines) never enter the
/// chip header.
pub fn wait_live_progress(raw: &str) -> Option<String> {
    let head = raw.lines().next()?.trim();
    if head.len() > 240 {
        return None;
    }
    let rest = head.strip_prefix("Waiting · ")?;
    let (_, status) = rest.rsplit_once(" · ")?;
    if let Some((elapsed, check_part)) = status.split_once(" (check #") {
        let check_digits = check_part.strip_suffix(')')?;
        if !is_valid_wait_duration_token(elapsed) {
            return None;
        }
        let checks: u64 = check_digits.parse().ok()?;
        if checks == 0 {
            return None;
        }
        return Some(format!("{elapsed} · check #{checks}"));
    }
    if let Some((elapsed, total)) = status.split_once(" / ")
        && is_valid_wait_duration_token(elapsed)
        && is_valid_wait_duration_token(total)
    {
        return Some(format!("{elapsed} / {total}"));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolCall;

    fn bot_call(name: &str, input: serde_json::Value) -> ToolCall {
        ToolCall::Unknown {
            name: name.into(),
            input: Some(input),
        }
    }

    #[test]
    fn a_bots_acts_read_as_what_it_did() {
        let call = |name: &str| {
            (
                crate::ToolCall::Unknown {
                    name: name.into(),
                    input: Some(serde_json::json!({})),
                },
                false,
            )
        };
        assert_eq!(
            work_summary(&[call("propose_plan"), call("read_session")], 0),
            "Proposed a plan · read 1 session"
        );
        assert_eq!(
            work_summary(&[call("delegate_work"), call("read_session")], 0),
            "Delegated work · read 1 session"
        );
        assert_eq!(
            tool_chip_content(&bot_call(
                "delegate_work",
                serde_json::json!({"title": "Fix auth tests", "project": "billing"})
            )),
            ("Delegated work", "Fix auth tests in billing".to_string())
        );
        assert!(
            bot_tool_kind(&bot_call("delegate_work", serde_json::json!({})))
                .is_some_and(BotToolKind::acts)
        );
        let memory = |command: &str| {
            (
                bot_call(
                    "memory",
                    serde_json::json!({"command": command, "path": "/project/testing.md"}),
                ),
                false,
            )
        };
        assert_eq!(
            work_summary(
                &[
                    memory("create"),
                    memory("str_replace"),
                    call("save_routine")
                ],
                1
            ),
            "Updated memory 2 times · saved a routine · 1 thought"
        );
        assert_eq!(
            work_summary(
                &[
                    memory("view"),
                    memory("view"),
                    memory("search"),
                    call("read_history")
                ],
                0
            ),
            "Read memory and 1 session · searched 1 time"
        );
    }

    #[test]
    fn memory_tools_name_the_file() {
        let chip = |name, input| tool_chip_content(&bot_call(name, input));
        let memory = |command: &str, path: &str| {
            chip(
                "memory",
                serde_json::json!({"command": command, "path": path}),
            )
        };
        assert_eq!(
            memory("view", "/you/MEMORY.md"),
            ("Read memory", "MEMORY.md".to_string())
        );
        assert_eq!(
            memory("str_replace", "/project/testing.md"),
            ("Updated memory", "testing.md".to_string())
        );
        assert_eq!(
            memory("insert", "/workspace/projects/invoice-demo.md"),
            ("Updated memory", "invoice-demo.md".to_string())
        );
        assert_eq!(
            memory("create", "/project/build.md"),
            ("Created memory", "build.md".to_string())
        );
        assert_eq!(
            memory("delete", "/project/old.md"),
            ("Deleted memory", "old.md".to_string())
        );
        assert_eq!(
            memory("view", "/project/"),
            ("Read memory", "project".to_string())
        );
        assert_eq!(
            chip(
                "memory",
                serde_json::json!({
                    "command": "rename",
                    "old_path": "/you/a.md",
                    "new_path": "/you/notes/b.md",
                })
            ),
            ("Renamed memory", "a.md → b.md".to_string())
        );
        assert_eq!(
            chip(
                "memory",
                serde_json::json!({"command": "search", "query": " rounding "})
            ),
            ("Searched memory", "\"rounding\"".to_string())
        );
        assert_eq!(
            chip("memory", serde_json::json!({})),
            ("Memory", String::new()),
            "a call still streaming its arguments"
        );
        assert_eq!(
            chip("search_history", serde_json::json!({"query": "flaky test"})),
            ("Searched history", "\"flaky test\"".to_string())
        );
        assert_eq!(
            chip("read_history", serde_json::json!({"session_id": "c1"})),
            ("Read a past session", String::new())
        );
        let acts = |command: &str| {
            bot_tool_kind(&bot_call("memory", serde_json::json!({"command": command})))
                .is_some_and(BotToolKind::acts)
        };
        assert!(acts("create") && acts("str_replace") && acts("rename"));
        assert!(!acts("view") && !acts("search"));
        for retired in ["read_notes", "write_note", "delete_note"] {
            assert_eq!(
                bot_tool_kind(&bot_call(retired, serde_json::json!({}))),
                None,
                "{retired}"
            );
        }
    }

    #[test]
    fn bot_tools_read_as_what_they_do() {
        let chip = |name, input| tool_chip_content(&bot_call(name, input));
        assert_eq!(
            chip("list_projects", serde_json::json!({})),
            ("List projects", String::new())
        );
        for name in ["list_routines", "list_schedule"] {
            assert_eq!(
                chip(name, serde_json::json!({})),
                ("Checked routines", String::new()),
                "{name}: old transcripts keep their chip"
            );
        }
        assert_eq!(
            chip(
                "list_sessions",
                serde_json::json!({"project": "Billing", "status": "active", "since_hours": 48})
            ),
            ("List sessions", "active, last 2d in Billing".to_string())
        );
        assert_eq!(
            chip("list_sessions", serde_json::json!({"since_hours": 0.5})),
            ("List sessions", "last 1h".to_string())
        );
        assert_eq!(
            chip("list_sessions", serde_json::json!({})),
            ("List sessions", "all".to_string())
        );
        assert_eq!(
            chip("list_sessions", serde_json::json!({"project": "Web"})),
            ("List sessions", "in Web".to_string())
        );
        assert_eq!(
            chip("search_sessions", serde_json::json!({"query": " invoice "})),
            ("Search sessions", "\"invoice\"".to_string())
        );
        assert_eq!(
            chip("read_session", serde_json::json!({"session_id": "c1"})),
            ("Read session", "c1".to_string())
        );
        assert_eq!(
            chip("session_activity", serde_json::json!({})),
            ("Checked recent activity", "last 24h".to_string())
        );
        assert_eq!(
            chip(
                "session_activity",
                serde_json::json!({"since_hours": 72, "project": "Billing"})
            ),
            ("Checked recent activity", "last 3d in Billing".to_string())
        );
        assert_eq!(
            chip("project_git", serde_json::json!({"project": " Billing "})),
            ("Read git state", "Billing".to_string())
        );
        let summary = tool_group_summary(&[
            (bot_call("list_sessions", serde_json::json!({})), false),
            (bot_call("search_sessions", serde_json::json!({})), false),
            (bot_call("read_session", serde_json::json!({})), false),
            (bot_call("read_session", serde_json::json!({})), true),
        ]);
        assert_eq!(
            summary,
            "Looked over your work · read 2 sessions · searched 1 time · 1 failed"
        );
        let summary = tool_group_summary(&[
            (bot_call("session_activity", serde_json::json!({})), false),
            (bot_call("project_git", serde_json::json!({})), false),
        ]);
        assert_eq!(
            summary,
            "Looked over your work · read git state of 1 project"
        );
    }

    #[test]
    fn shortcut_tools_name_the_button() {
        let chip = |name, input| tool_chip_content(&bot_call(name, input));
        assert_eq!(
            chip("list_shortcuts", serde_json::json!({})),
            ("Checked shortcuts", String::new())
        );
        assert_eq!(
            chip(
                "save_shortcut",
                serde_json::json!({"label": " Fix tests ", "icon": "bug", "request": "Fix {input}"})
            ),
            ("Saved a shortcut", "Fix tests".to_string())
        );
        assert_eq!(
            chip("delete_shortcut", serde_json::json!({"id": "s1"})),
            ("Removed a shortcut", String::new())
        );
        let kind = |name| bot_tool_kind(&bot_call(name, serde_json::json!({}))).unwrap();
        assert!(!kind("list_shortcuts").acts());
        assert!(kind("save_shortcut").acts() && kind("delete_shortcut").acts());
        let call = |name: &str| (bot_call(name, serde_json::json!({})), false);
        assert_eq!(
            work_summary(
                &[
                    call("list_shortcuts"),
                    call("save_shortcut"),
                    call("save_shortcut"),
                    call("delete_shortcut")
                ],
                0
            ),
            "Saved 2 shortcuts · removed a shortcut · looked over your work"
        );
    }

    #[test]
    fn decision_and_topic_tools_read_as_what_they_do() {
        let chip = |name, input| tool_chip_content(&bot_call(name, input));
        assert_eq!(
            chip(
                "record_decision",
                serde_json::json!({"decision": " Merge when green\n", "quote": "pr 给 main"})
            ),
            ("Decision recorded", "Merge when green".to_string())
        );
        assert_eq!(
            chip("list_decisions", serde_json::json!({"query": "merge"})),
            ("Checked decisions", "\"merge\"".to_string())
        );
        assert_eq!(
            chip("list_decisions", serde_json::json!({})),
            ("Checked decisions", String::new())
        );
        assert_eq!(
            chip(
                "finish_topic",
                serde_json::json!({"title": "Release prep", "summary": "…"})
            ),
            ("Summarized topic", "Release prep".to_string())
        );
        let kind = |name| bot_tool_kind(&bot_call(name, serde_json::json!({}))).unwrap();
        assert!(kind("record_decision").acts() && kind("finish_topic").acts());
        assert!(!kind("list_decisions").acts());
        let call = |name: &str| (bot_call(name, serde_json::json!({})), false);
        assert_eq!(
            work_summary(
                &[
                    call("list_decisions"),
                    call("record_decision"),
                    call("record_decision")
                ],
                0
            ),
            "Recorded 2 decisions · looked over your work"
        );
        assert_eq!(
            work_summary(&[call("read_history"), call("finish_topic")], 0),
            "Summarized the topic · read 1 session"
        );
    }

    #[test]
    fn subagent_chips_name_the_agent() {
        // The subagent tool's chip names the agent the doc keeps; the task
        // and its live detail are the session-level subagent panel's.
        let call = ToolCall::Unknown {
            name: "subagent".into(),
            input: Some(serde_json::json!({
                "agent": "planner",
                "task": "Plan the live tool card\n(step by step)",
                "cwd": "/repo",
                "async": false,
            })),
        };
        assert_eq!(
            tool_chip_content(&call),
            ("Subagent", "planner".to_string())
        );
        let call = ToolCall::Unknown {
            name: "subagent".into(),
            input: None,
        };
        assert_eq!(tool_chip_content(&call), ("Subagent", String::new()));
        // Other catalogue tools are named by their row, never by the raw name.
        let call = ToolCall::Unknown {
            name: "send_message".into(),
            input: None,
        };
        assert_eq!(tool_chip_content(&call), ("Sent message", String::new()));
        let call = ToolCall::Unknown {
            name: "an_unlisted_tool".into(),
            input: None,
        };
        assert_eq!(
            tool_chip_content(&call),
            ("An unlisted tool", String::new())
        );
    }

    fn script(code: &str) -> ToolCall {
        ToolCall::Unknown {
            name: CODEMODE_TOOL.into(),
            input: Some(serde_json::json!({ "code": code })),
        }
    }

    #[test]
    fn script_chips_name_the_tools_the_script_calls() {
        let call = script(
            "const [a, b] = await Promise.all([\n  tools.read({ path: 'x' }),\n  tools.bash({ command: 'ls' }),\n]);\nawait tools.read({ path: 'y' });",
        );
        assert_eq!(
            tool_chip_content(&call),
            ("Script", "read, bash".to_string())
        );
        // Bracket access, and MCP tools by their tool name.
        let call = script(
            "await tools[\"my-tool\"]({});\nawait tools.mcp__mvp_lab_discord__search({ q: 1 });",
        );
        assert_eq!(
            tool_chip_content(&call),
            ("Script", "my-tool, search".to_string())
        );
        // Lookalikes are not the `tools` global.
        assert!(
            script_tools("ALL_TOOLS.map(t => t.name); myTools.x(); a.tools.y(); tools.").is_empty()
        );
        // No tool calls: the first line of code that is not the options header.
        let call = script("// @options: {\"timeout_ms\": 1000}\n\nreturn 6 * 7;");
        assert_eq!(
            tool_chip_content(&call),
            ("Script", "return 6 * 7;".to_string())
        );
        // A script the doc did not keep still labels as a script.
        let call = ToolCall::Unknown {
            name: CODEMODE_TOOL.into(),
            input: None,
        };
        assert_eq!(tool_chip_content(&call), ("Script", String::new()));
        assert_eq!(codemode_script(&call), None);
    }

    #[test]
    fn script_chips_prefer_leading_comment_and_single_bash_command() {
        // Leading descriptive `//` comment wins over tool names and bash commands.
        let commented = script(
            "\n  //   Inspect git   status and recent commits\nawait tools.bash({ command: 'git status' });",
        );
        assert_eq!(
            tool_chip_content(&commented),
            (
                "Script",
                "Inspect git status and recent commits".to_string()
            )
        );
        // `// @options:` header is skipped before checking for a descriptive comment.
        let with_options = script(
            "// @options: {\"timeout_ms\": 5000}\n\n/// Check disk usage\nawait tools.read({ path: 'a' });",
        );
        assert_eq!(
            tool_chip_content(&with_options),
            ("Script", "Check disk usage".to_string())
        );
        // Empty leading `//` falls through to tool/command extraction.
        let empty_comment = script("//   \nawait tools.read({ path: 'a' });");
        assert_eq!(
            tool_chip_content(&empty_comment),
            ("Script", "read".to_string())
        );
        // Single-`bash` script extracts the literal `command:` string (single, double, backtick, bracket access).
        assert_eq!(
            tool_chip_content(&script(
                "await tools.bash({ command: \"git status --short\" });"
            )),
            ("Script", "git status --short".to_string())
        );
        assert_eq!(
            tool_chip_content(&script(
                "await tools.bash({ timeout: 30, command: 'ls -la' });"
            )),
            ("Script", "ls -la".to_string())
        );
        assert_eq!(
            tool_chip_content(&script(
                "await tools[\"bash\"]({ \"command\": \"echo \\\"hi\\\"\\necho bye\" });"
            )),
            ("Script", "echo \"hi\"".to_string())
        );
        assert_eq!(
            tool_chip_content(&script(
                "await tools.bash({ command: `\n  rg -n 'foo' crates/\n  git diff\n` });"
            )),
            ("Script", "rg -n 'foo' crates/".to_string())
        );
        assert_eq!(
            tool_chip_content(&script(
                "await tools.bash({ command: `\\n  cargo fmt --check\\n  git status` });"
            )),
            ("Script", "cargo fmt --check".to_string())
        );
        // Nested objects / ternaries with `.command` do not shadow the top-level `command:` key.
        assert_eq!(
            tool_chip_content(&script(
                "await tools.bash({ escalate: { label: 'command: fake' }, command: 'ssh web uptime' });"
            )),
            ("Script", "ssh web uptime".to_string())
        );
        // Backtick string containing `${` interpolation falls back to `"bash"`.
        assert_eq!(
            tool_chip_content(&script("await tools.bash({ command: `git log -n ${n}` });")),
            ("Script", "bash".to_string())
        );
        // Non-literal command expression falls back to `"bash"`.
        assert_eq!(
            tool_chip_content(&script("await tools.bash({ command: cmdVar });")),
            ("Script", "bash".to_string())
        );
        // Multi-tool scripts stay as the tool list.
        let multi =
            script("await tools.read({ path: 'a' });\nawait tools.bash({ command: 'ls' });");
        assert_eq!(
            tool_chip_content(&multi),
            ("Script", "read, bash".to_string())
        );
    }

    #[test]
    fn tool_param_is_code_separates_code_targets_from_prose() {
        assert!(tool_param_is_code(&ToolCall::Exec {
            command: "ls".into()
        }));
        assert!(tool_param_is_code(&ToolCall::ReadFile {
            path: "README.md".into()
        }));
        assert!(tool_param_is_code(&ToolCall::WriteFile {
            path: "a.rs".into(),
            content: None
        }));
        assert!(tool_param_is_code(&ToolCall::EditFile {
            path: "a.rs".into(),
            old_string: None,
            new_string: None
        }));
        assert!(tool_param_is_code(&ToolCall::ApplyPatch { path: None }));
        assert!(tool_param_is_code(&ToolCall::Search {
            pattern: "foo".into(),
            path: None
        }));
        assert!(tool_param_is_code(&ToolCall::Glob {
            pattern: "**/*.rs".into()
        }));
        assert!(tool_param_is_code(&ToolCall::WebFetch {
            url: "https://example.com".into(),
            prompt: None
        }));
        assert!(tool_param_is_code(&script("return 1;")));

        assert!(!tool_param_is_code(&ToolCall::WebSearch {
            query: "rust gpui".into()
        }));
        assert!(!tool_param_is_code(&ToolCall::Todo { items: vec![] }));
        assert!(!tool_param_is_code(&bot_call(
            "delegate_work",
            serde_json::json!({"title": "Fix bug"})
        )));
        assert!(!tool_param_is_code(&ToolCall::Unknown {
            name: TOOL_SEARCH_TOOL.into(),
            input: Some(serde_json::json!({"query": "discord"})),
        }));
        assert!(!tool_param_is_code(&ToolCall::Mcp {
            server: "github".into(),
            tool: "create_issue".into(),
            input: None,
        }));
    }

    #[test]
    fn tool_search_chips_show_their_query() {
        let call = ToolCall::Unknown {
            name: TOOL_SEARCH_TOOL.into(),
            input: Some(serde_json::json!({ "query": "discord messages" })),
        };
        assert_eq!(
            tool_chip_content(&call),
            ("Find tools", "discord messages".to_string())
        );
    }

    #[test]
    fn group_summaries_count_scripts_with_commands() {
        let exec = ToolCall::Exec {
            command: "ls".into(),
        };
        let read = ToolCall::ReadFile { path: "a".into() };
        assert_eq!(
            tool_group_summary(&[(script(""), false), (read.clone(), false)]),
            "Ran 1 script · read 1 file"
        );
        assert_eq!(
            tool_group_summary(&[
                (script(""), false),
                (exec.clone(), false),
                (exec, true),
                (read, false),
            ]),
            "Ran 2 commands and 1 script · read 1 file · 1 failed"
        );
        let search = ToolCall::Unknown {
            name: TOOL_SEARCH_TOOL.into(),
            input: None,
        };
        assert_eq!(
            tool_group_summary(&[(search.clone(), false)]),
            "Searched 1 time"
        );
        assert_eq!(
            work_summary(&[(search.clone(), false), (search, true)], 2),
            "Searched 2 times · 2 thoughts · 1 failed"
        );
    }

    #[test]
    fn subagent_call_info_extracts_agent_task_and_async() {
        // Complete: agent/task/async all present.
        let call = ToolCall::Unknown {
            name: "subagent".into(),
            input: Some(serde_json::json!({
                "agent": "planner",
                "task": "Plan the panel",
                "async": true,
                "cwd": "/secret",
            })),
        };
        let info = subagent_call_info(&call).expect("extracts");
        assert_eq!(info.agent, "planner");
        assert_eq!(info.task, "Plan the panel");
        assert!(info.is_async);
        // Missing async defaults to sync (the sync tool call omitted it).
        let call = ToolCall::Unknown {
            name: "subagent".into(),
            input: Some(serde_json::json!({ "agent": "actor", "task": "T" })),
        };
        let info = subagent_call_info(&call).expect("extracts");
        assert!(!info.is_async);
        // Missing task defaults to empty.
        let call = ToolCall::Unknown {
            name: "subagent".into(),
            input: Some(serde_json::json!({ "agent": "actor" })),
        };
        assert_eq!(subagent_call_info(&call).unwrap().task, "");
        // Missing agent → None.
        let call = ToolCall::Unknown {
            name: "subagent".into(),
            input: Some(serde_json::json!({ "task": "T" })),
        };
        assert!(subagent_call_info(&call).is_none());
        // Non-subagent calls (typed or other Unknown) → None.
        assert!(
            subagent_call_info(&ToolCall::Exec {
                command: "ls".into()
            })
            .is_none()
        );
        assert!(
            subagent_call_info(&ToolCall::Unknown {
                name: "send_message".into(),
                input: None,
            })
            .is_none()
        );
    }

    #[test]
    fn desktop_tools_render_chips_and_redact_typed_text() {
        let chip = |name, input| tool_chip_content(&bot_call(name, input));
        assert_eq!(
            chip("desktop_windows", serde_json::json!({ "action": "list" })),
            ("Desktop windows", "list".to_string())
        );
        assert_eq!(
            chip(
                "desktop_windows",
                serde_json::json!({ "action": "focus", "windowId": 42 })
            ),
            ("Desktop windows", "focus #42".to_string())
        );
        assert_eq!(
            chip("desktop_inspect_ui", serde_json::json!({ "windowId": 7 })),
            ("Inspect UI", "window #7".to_string())
        );
        assert_eq!(
            chip(
                "desktop_screenshot",
                serde_json::json!({ "windowId": 9, "maxDimension": 1280 })
            ),
            ("Desktop screenshot", "window #9".to_string())
        );
        assert_eq!(
            chip("desktop_screenshot", serde_json::json!({ "displayId": 2 })),
            ("Desktop screenshot", "display #2".to_string())
        );
        assert_eq!(
            chip(
                "desktop_act",
                serde_json::json!({
                    "actions": [{ "type": "type_text", "text": "super-secret-password" }]
                })
            ),
            ("Desktop action", "type_text".to_string())
        );
        assert_eq!(
            chip(
                "desktop_act",
                serde_json::json!({
                    "actions": [
                        { "type": "click", "x": 10, "y": 20 },
                        { "type": "type_text", "text": "secret" }
                    ]
                })
            ),
            ("Desktop action", "2 actions".to_string())
        );
        // Sanitized kept input (`actions: ["click", "type_text"]`) formats identically
        // and never retains typed secrets.
        let raw_act = bot_call(
            "desktop_act",
            serde_json::json!({
                "actions": [
                    { "type": "click", "x": 10, "y": 20 },
                    { "type": "type_text", "text": "secret-token" }
                ]
            }),
        );
        let kept = super::super::kept_input(&raw_act).expect("kept");
        assert!(!kept.to_string().contains("secret-token"));
        let kept_call = ToolCall::Unknown {
            name: "desktop_act".into(),
            input: Some(kept),
        };
        assert_eq!(
            tool_chip_content(&kept_call),
            ("Desktop action", "2 actions".to_string())
        );

        // Mutating classification matches read-only gating rules.
        let list_call = bot_call("desktop_windows", serde_json::json!({ "action": "list" }));
        let focus_call = bot_call(
            "desktop_windows",
            serde_json::json!({ "action": "focus", "windowId": 1 }),
        );
        assert!(
            !desktop_tool_kind(&list_call)
                .unwrap()
                .mutates(Some(&serde_json::json!({"action": "list"})))
        );
        assert!(
            desktop_tool_kind(&focus_call)
                .unwrap()
                .mutates(Some(&serde_json::json!({"action": "focus"})))
        );
        assert!(!DesktopToolKind::InspectUi.mutates(None));
        assert!(!DesktopToolKind::Screenshot.mutates(None));
        assert!(DesktopToolKind::Act.mutates(None));
        assert!(DesktopToolKind::Run.mutates(None));

        // desktop_run classifies as DesktopToolKind::Run, shows concise app/goal,
        // and redacts secret/token-like substrings.
        let run_call = bot_call(
            "desktop_run",
            serde_json::json!({
                "app": "Notes",
                "goal": "Create a release checklist note",
                "maxSteps": 10
            }),
        );
        assert_eq!(desktop_tool_kind(&run_call), Some(DesktopToolKind::Run));
        assert_eq!(
            tool_chip_content(&run_call),
            ("Desktop run", "Delegated task".to_string())
        );
        let secret_run = bot_call(
            "desktop_run",
            serde_json::json!({
                "app": "Safari",
                "goal": "Log in with password=hunter2 and sk-proj1234567890abcdef"
            }),
        );
        let (run_label, run_detail) = tool_chip_content(&secret_run);
        assert_eq!(run_label, "Desktop run");
        assert_eq!(run_detail, "Delegated task");
        assert!(!run_detail.contains("hunter2"));
        assert!(!run_detail.contains("sk-proj1234567890abcdef"));
        assert!(!run_detail.contains("Log in"));

        // Summary counts desktop calls under the desktop group.
        assert_eq!(
            tool_group_summary(&[
                (list_call, false),
                (bot_call("desktop_screenshot", serde_json::json!({})), false),
                (run_call, false),
            ]),
            "Used desktop control 3 times"
        );
    }

    #[test]
    fn wait_tool_chip_summary_and_plugin_prefix() {
        let bare = bot_call(
            "wait",
            serde_json::json!({
                "label": "PR #186 CI",
                "command": "gh pr checks 186",
                "until": "exit_zero",
                "interval": 10,
                "timeout": 600
            }),
        );
        assert_eq!(tool_chip_content(&bare), ("Wait", "PR #186 CI".to_string()));
        assert!(!tool_param_is_code(&bare));
        let display = super::super::tool_display(&bare);
        assert_eq!(display.icon, "wait");
        assert_eq!(super::super::tool_icon(display.icon).desktop, "hourglass");
        assert_eq!(super::super::tool_icon(display.icon).sf_symbol, "hourglass");

        let plugin_prefixed = bot_call(
            "mcp_cypher-antigravity_cypher_wait",
            serde_json::json!({ "label": "cargo test", "pid": 4242 }),
        );
        assert_eq!(
            tool_chip_content(&plugin_prefixed),
            ("Wait", "cargo test".to_string())
        );
        assert_eq!(super::super::tool_display(&plugin_prefixed).icon, "wait");

        assert_eq!(
            tool_group_summary(&[(bare.clone(), false)]),
            "Waited 1 time"
        );
        assert_eq!(
            tool_group_summary(&[(bare, false), (plugin_prefixed, false)]),
            "Waited 2 times"
        );
        assert!(is_wait_tool(&bot_call("wait", serde_json::json!({}))));
        assert!(is_wait_tool(&bot_call(
            "mcp_cypher-antigravity_cypher_wait",
            serde_json::json!({})
        )));
        assert!(!is_wait_tool(&ToolCall::Exec {
            command: "sleep 5".into()
        }));

        assert_eq!(
            wait_live_progress("Waiting · PR #186 CI · 1m 20s (check #8)\nbuild pending"),
            Some("1m 20s · check #8".to_string())
        );
        assert_eq!(
            wait_live_progress("Waiting · a · b · 12s (check #1)"),
            Some("12s · check #1".to_string())
        );
        assert_eq!(
            wait_live_progress("Waiting · Slurm job · 1h 5m 10s (check #40)"),
            Some("1h 5m 10s · check #40".to_string())
        );
        assert_eq!(
            wait_live_progress("Waiting · Cooldown · 15s / 30s"),
            Some("15s / 30s".to_string())
        );
        assert_eq!(
            wait_live_progress("Waiting · Cooldown · 15s / secret"),
            None
        );
        assert_eq!(wait_live_progress("random stdout line"), None);
        assert_eq!(wait_live_progress("Waiting · x · 12s (check #0)"), None);
        assert_eq!(
            wait_live_progress("Waiting · x · secret_token (check #2)"),
            None
        );
    }
}
