//! A permission request from the Runtime's permission extension
//! (`pi-runtime/policy/core.ts` `approvalTitle`), read
//! out of the plain question it arrives as so the question card can lay it out:
//! the question, then one `Label: value` line per fact, a `Change:` or `Input:`
//! block last. A request is recognised by its "Deny and stop" option, which
//! only the extension offers; anything that does not parse stays an ordinary
//! question.
//!
//! A Runtime with the permission card (docs/design/permission-card.md) sends
//! its sections beside the question (`PermissionPrompt.card`): [`card_view`]
//! is the one rule both desktop cards draw from (§6.1), and the plain-text
//! [`parse`] stays the fallback for a Runtime without it (§6.3).

use cypher_proto::{CardSegment, PermissionCard, UserInputQuestion};

use super::split_question_context;

const STOP_OPTION: &str = "Deny and stop";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FactKind {
    Path,
    Matches,
    Domain,
    Tool,
    Command,
    /// What the agent says a command outside the sandbox is for.
    Purpose,
    /// A command pattern the approval would allow from now on.
    Pattern,
    Reason,
    /// A sentence about the network for this command.
    Network,
    /// A sentence worth knowing before answering.
    Note,
    /// Why the reviewing model asked instead of approving.
    Review,
}

impl FactKind {
    fn parse(label: &str) -> Option<Self> {
        Some(match label {
            "Path" => Self::Path,
            "Matches" => Self::Matches,
            "Domain" => Self::Domain,
            "Tool" => Self::Tool,
            "Command" => Self::Command,
            "Purpose" => Self::Purpose,
            "Pattern" => Self::Pattern,
            "Reason" => Self::Reason,
            "Network" => Self::Network,
            "Note" => Self::Note,
            "Review" => Self::Review,
            _ => return None,
        })
    }

    /// The row label; sentences (network, notes, the review) have none.
    pub fn label(self) -> Option<&'static str> {
        Some(match self {
            Self::Path => "Path",
            Self::Matches => "Matches",
            Self::Domain => "Domain",
            Self::Tool => "Tool",
            Self::Command => "Command",
            Self::Purpose => "Purpose",
            Self::Pattern => "Pattern",
            Self::Reason => "Reason",
            Self::Network | Self::Note | Self::Review => return None,
        })
    }

    /// Paths, patterns, domains and commands read best in the code face.
    pub fn monospace(self) -> bool {
        matches!(
            self,
            Self::Path | Self::Matches | Self::Domain | Self::Tool | Self::Command | Self::Pattern
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    pub kind: FactKind,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRequest {
    pub question: String,
    pub facts: Vec<Fact>,
    /// `("Change", diff)` or `("Input", tool input)`.
    pub block: Option<(String, String)>,
    /// A secret or Cypher's own data is at stake.
    pub serious: bool,
}

impl PermissionRequest {
    pub fn rows(&self) -> impl Iterator<Item = &Fact> {
        self.facts.iter().filter(|fact| fact.kind.label().is_some())
    }

    pub fn sentences(&self) -> impl Iterator<Item = &Fact> {
        self.facts.iter().filter(|fact| fact.kind.label().is_none())
    }
}

/// The card's tone: an ordinary request, or a floor case (one the policy
/// never approves automatically). Only the header's icon shows it — a
/// shield or a warning triangle, both in neutral ink; no text is coloured.
/// The rule is the shared one ([`cypher_proto::PermissionCard::tone`]): the
/// Needs you item for the request draws the same icon from it.
pub use cypher_proto::PermissionTone as CardTone;

/// A permission card's sections in the order the desktop draws them.
///
/// The formal layout (docs/development/permission-card-2.md; `heading` set):
/// the header ("Permission request · <category>"), the title, the fixed
/// fields as label/value rows, a thin rule and the "Approval required" line,
/// then the collapsed Details fold holding the body under its label and the
/// `more` rows. A card from an earlier Runtime (no heading) draws as before:
/// the risk label, the title, why, the relation paragraphs, the fold. All of
/// it is the card's own text in one language; nothing is worded here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardView {
    pub tone: CardTone,
    /// "Permission request", in the formal layout.
    pub heading: Option<String>,
    /// The category (the wire's `risk` label): the header's second half.
    pub risk: String,
    pub title: Vec<CardSegment>,
    /// The required line (formal) or the why paragraph (earlier).
    pub why: Vec<CardSegment>,
    /// The fixed fields (formal) or paragraphs; empty when there are none.
    pub relation: Vec<Vec<CardSegment>>,
    pub fold: Vec<CardSegment>,
    /// The label over the details body, in the formal layout.
    pub body_label: Option<String>,
    pub details: Vec<CardSegment>,
    /// Rows inside the fold after the body (formal layout).
    pub more: Vec<Vec<CardSegment>>,
    pub change: Option<String>,
}

impl CardView {
    /// Whether the card has the formal layout: its rows are label/value fields.
    pub fn formal(&self) -> bool {
        self.heading.is_some()
    }

    /// The header line's words: "Permission request · <category>", or the
    /// category alone on an earlier card (whose surfaces put their own
    /// "Permission request" ahead of it). The vectors' `header`.
    #[cfg(test)]
    pub fn header(&self) -> String {
        match &self.heading {
            Some(heading) => format!("{heading} · {}", self.risk),
            None => self.risk.clone(),
        }
    }
}

/// A field row as its label (without the trailing colon) and its value: the
/// row's opening label segment, the rest. A row that opens with no label
/// reads as a value without one.
pub fn field_parts(row: &[CardSegment]) -> (Option<String>, &[CardSegment]) {
    match row.split_first() {
        Some((first, rest)) if first.label => (
            Some(
                first
                    .text
                    .trim_end()
                    .trim_end_matches([':', '：'])
                    .trim_end()
                    .to_owned(),
            ),
            rest,
        ),
        _ => (None, row),
    }
}

/// The card as the desktop shows it: in the card's language, else English.
pub fn card_view(card: &PermissionCard) -> CardView {
    card_view_in(card, &card.lang)
}

/// The card in `lang` (`zh`, `en`), else English.
pub fn card_view_in(card: &PermissionCard, lang: &str) -> CardView {
    let text = match (lang, &card.text.zh) {
        ("zh", Some(zh)) => zh,
        _ => &card.text.en,
    };
    CardView {
        tone: card.tone(),
        heading: text.heading.clone(),
        risk: text.risk.clone(),
        title: text.title.clone(),
        why: text.why.clone(),
        relation: text
            .relation
            .iter()
            .filter(|paragraph| !paragraph.is_empty())
            .cloned()
            .collect(),
        fold: text.fold.clone(),
        body_label: text.body_label.clone(),
        details: card.details.body.clone(),
        more: text
            .more
            .iter()
            .filter(|row| !row.is_empty())
            .cloned()
            .collect(),
        change: card
            .details
            .change
            .clone()
            .filter(|change| !change.trim().is_empty()),
    }
}

/// Segments as plain text: what a copy, a headline or a tooltip reads.
pub fn plain(segments: &[CardSegment]) -> String {
    segments
        .iter()
        .map(|segment| segment.text.as_str())
        .collect()
}

/// Segments in the vectors' flat form: code in backticks, marked spans in
/// brackets, labels as they read.
#[cfg(test)]
pub fn flat(segments: &[CardSegment]) -> String {
    segments
        .iter()
        .map(|segment| {
            if segment.mark.is_some() {
                format!("[{}]", segment.text)
            } else if segment.code {
                format!("`{}`", segment.text)
            } else {
                segment.text.clone()
            }
        })
        .collect()
}

/// What a mark says about its span, for the tooltip (design §5.5).
pub fn mark_label(mark: &str) -> &'static str {
    match mark {
        "sensitive" => "Sensitive or secret file",
        "outside-host" => "A host beyond this machine",
        "outside-path" => "Outside the project folders",
        "permission-system" => "Part of the permission system",
        "other-task" => "Another chat's or task's work",
        "remote" => "On a remote",
        _ => "Marked",
    }
}

/// How much an option weighs on the card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionRole {
    /// The narrowest approval: the filled button.
    Primary,
    /// A broader approval.
    Secondary,
    Deny,
    /// Deny and stop the turn.
    Stop,
}

/// Each option's role. The first approval is the primary one: the extension
/// lists the narrowest first.
pub fn option_roles(options: &[String]) -> Vec<OptionRole> {
    let mut primary_taken = false;
    options
        .iter()
        .map(|label| match label.as_str() {
            STOP_OPTION => OptionRole::Stop,
            cypher_proto::CU_STOP_OPTION if is_desktop_checkpoint(options) => OptionRole::Stop,
            "Deny" => OptionRole::Deny,
            _ if !primary_taken => {
                primary_taken = true;
                OptionRole::Primary
            }
            _ => OptionRole::Secondary,
        })
        .collect()
}

pub fn is_desktop_checkpoint(options: &[String]) -> bool {
    options
        .iter()
        .any(|o| o == cypher_proto::CU_CONTINUE_OPTION)
        && options.iter().any(|o| o == cypher_proto::CU_STOP_OPTION)
        && options.iter().all(|o| {
            o == cypher_proto::CU_CONTINUE_OPTION
                || o == cypher_proto::CU_STOP_OPTION
                || o.starts_with(cypher_proto::CU_SHOW_APP_PREFIX)
        })
}

pub fn is_desktop_show_option(options: &[String], label: &str) -> bool {
    is_desktop_checkpoint(options) && label.starts_with(cypher_proto::CU_SHOW_APP_PREFIX)
}

/// The letter that picks each option: Y the first approval, O a "Once"
/// beside a lasting one ("Always in <project>", Once), C an approval for
/// this chat, A always, N deny, S deny and stop. ⌘↵ also picks the first
/// approval; number keys still pick by position.
pub fn shortcut_keys(options: &[String]) -> Vec<Option<&'static str>> {
    option_roles(options)
        .into_iter()
        .zip(options)
        .map(|(role, label)| match role {
            OptionRole::Primary if is_desktop_checkpoint(options) => None,
            OptionRole::Primary => Some("y"),
            OptionRole::Secondary if label == "Once" => Some("o"),
            OptionRole::Secondary if label.starts_with("Always") => Some("a"),
            OptionRole::Secondary if label.ends_with("this chat") => Some("c"),
            OptionRole::Secondary => None,
            OptionRole::Deny => Some("n"),
            OptionRole::Stop => Some("s"),
        })
        .collect()
}

/// The option a key press picks on a permission card, if any. Letters only
/// without modifiers (⌘C must stay Copy); Enter only with ⌘, so an Enter
/// typed as the card appears never approves anything.
pub fn option_for_key(
    options: &[String],
    key: &str,
    platform: bool,
    other_modifiers: bool,
) -> Option<usize> {
    if other_modifiers {
        return None;
    }
    if key == "enter" {
        return (platform && !is_desktop_checkpoint(options))
            .then(|| {
                option_roles(options)
                    .iter()
                    .position(|role| *role == OptionRole::Primary)
            })
            .flatten();
    }
    if platform {
        return None;
    }
    shortcut_keys(options)
        .iter()
        .position(|shortcut| *shortcut == Some(key))
}

/// Whether a question is a permission prompt: it says so
/// (`question.permission`), or — from a Runtime that does not mark its
/// prompts — offers "Deny and stop".
pub fn is_permission_prompt(question: &UserInputQuestion) -> bool {
    question.permission.is_some() || question.options.iter().any(|option| option == STOP_OPTION)
}

/// A permission prompt as its question, facts and block. A marked prompt
/// always reads as one, however its context is laid out; an unmarked one
/// only when its context starts with a fact.
///
/// A value runs over several lines (a multi-line command, a reason with line
/// breaks): the extension indents its lines after the first, and an older
/// extension leaves them as they are — any line that is not a known
/// `Label: value` continues the fact before it.
pub fn parse(question: &UserInputQuestion, prompt: &str) -> Option<PermissionRequest> {
    if question.multi_select || !is_permission_prompt(question) {
        return None;
    }
    let marked = question.permission.is_some();
    let (question_text, context) = split_question_context(prompt);
    let mut facts: Vec<Fact> = Vec::new();
    let mut block: Option<(String, Vec<&str>)> = None;
    for line in context.as_deref().unwrap_or_default().lines() {
        if let Some((_, lines)) = block.as_mut() {
            lines.push(line);
            continue;
        }
        // Indented: always the value before going on.
        let continued = line.strip_prefix("  ");
        if continued.is_none() {
            if matches!(line.trim_end(), "Change:" | "Input:") {
                block = Some((line.trim_end().trim_end_matches(':').to_owned(), Vec::new()));
                continue;
            }
            if let Some((kind, value)) = line
                .split_once(": ")
                .and_then(|(label, value)| Some((FactKind::parse(label)?, value)))
            {
                facts.push(Fact {
                    kind,
                    value: value.trim().to_owned(),
                });
                continue;
            }
        }
        match facts.last_mut() {
            Some(fact) => {
                fact.value.push('\n');
                fact.value.push_str(continued.unwrap_or(line).trim_end());
            }
            None if line.trim().is_empty() => {}
            // Text ahead of any fact: a sentence, on a prompt that says it
            // is a permission request.
            None if marked => facts.push(Fact {
                kind: FactKind::Note,
                value: line.trim().to_owned(),
            }),
            None => return None,
        }
    }
    for fact in &mut facts {
        fact.value.truncate(fact.value.trim_end().len());
    }
    if facts.is_empty() && !marked {
        return None;
    }
    let serious = question_text.contains("sensitive")
        || question_text.contains("Cypher's own")
        || question_text.contains("outside the sandbox");
    Some(PermissionRequest {
        question: question_text,
        facts,
        block: block
            .map(|(label, lines)| (label, lines.join("\n").trim_end().to_owned()))
            .filter(|(_, text)| !text.is_empty()),
        serious,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The vectors (docs/design/permission-card.md §9): every card row's
    /// sections, in both languages, are what the card view draws; the
    /// fallback row reads through today's parse.
    fn vectors() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../../../protocol/vectors/permission-card-v1.json"
        ))
        .expect("permission-card-v1.json")
    }

    fn case_question(case: &serde_json::Value) -> UserInputQuestion {
        let text = case["question"].as_str().unwrap().to_owned();
        UserInputQuestion {
            id: "q".into(),
            header: text.clone(),
            question: text,
            options: serde_json::from_value(case["options"].clone()).unwrap(),
            multi_select: false,
            permission: Some(serde_json::from_value(case["permission"].clone()).unwrap()),
            asked_by: None,
        }
    }

    #[test]
    fn the_card_view_draws_every_vector_row_in_both_languages() {
        let vectors = vectors();
        let mut drawn = 0;
        for case in vectors["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let question = case_question(case);
            let Some(card) = question.permission.as_ref().unwrap().card.as_ref() else {
                continue;
            };
            assert!(
                parse(&question, &question.question).is_some(),
                "{name}: a carded prompt is still a permission request"
            );
            for lang in ["en", "zh"] {
                let want = &case["lines"][lang];
                let view = card_view_in(card, lang);
                let relation: Vec<String> = view.relation.iter().map(|p| flat(p)).collect();
                let more: Vec<String> = view.more.iter().map(|p| flat(p)).collect();
                let got = serde_json::json!({
                    "heading": view.heading,
                    "category": view.risk,
                    "header": view.header(),
                    "tone": view.tone.name(),
                    "title": flat(&view.title),
                    "relation": relation,
                    "why": flat(&view.why),
                    "fold": flat(&view.fold),
                    "bodyLabel": view.body_label,
                    "details": flat(&view.details),
                    "more": more,
                });
                let mut want = want.clone();
                if let Some(change) = want.as_object_mut().unwrap().remove("change") {
                    assert_eq!(
                        view.change.as_deref(),
                        change.as_str(),
                        "{name} ({lang}): change"
                    );
                }
                assert_eq!(got, want, "{name} ({lang})");
            }
            // Shown: the card's own language.
            assert_eq!(
                card_view(card),
                card_view_in(card, &card.lang),
                "{name}: shown in its language"
            );
            drawn += 1;
        }
        assert_eq!(drawn, 17, "every card row");
    }

    #[test]
    fn a_field_row_splits_into_its_label_and_value() {
        let vectors = vectors();
        let card: PermissionCard =
            serde_json::from_value(vectors["cases"][0]["permission"]["card"].clone()).unwrap();
        let view = card_view_in(&card, "en");
        assert!(view.formal());
        assert_eq!(
            view.header(),
            "Permission request · Data leaves this machine"
        );
        let fields: Vec<(String, String)> = view
            .relation
            .iter()
            .map(|row| {
                let (label, value) = field_parts(row);
                (label.unwrap(), plain(value))
            })
            .collect();
        assert_eq!(
            fields
                .iter()
                .map(|(label, _)| label.as_str())
                .collect::<Vec<_>>(),
            [
                "Requested by",
                "Target",
                "Purpose",
                "Effect",
                "Reversibility"
            ]
        );
        let zh = card_view_in(&card, "zh");
        assert_eq!(field_parts(&zh.relation[0]).0.as_deref(), Some("请求方"));
        assert_eq!(zh.header(), "权限请求 · 数据离开本机");
        // An earlier card (no heading) keeps the risk label alone.
        let mut earlier = card.clone();
        earlier.text.en.heading = None;
        assert!(!card_view_in(&earlier, "en").formal());
        assert_eq!(
            card_view_in(&earlier, "en").header(),
            "Data leaves this machine"
        );
        let unlabeled = [CardSegment {
            text: "x".into(),
            code: false,
            label: false,
            mark: None,
        }];
        assert_eq!(field_parts(&unlabeled).0, None);
    }

    #[test]
    fn a_card_without_chinese_shows_english() {
        let vectors = vectors();
        let case = &vectors["cases"][0];
        let mut question = case_question(case);
        let card = question.permission.as_mut().unwrap().card.as_mut().unwrap();
        assert_eq!(card.lang, "zh");
        let english = card_view_in(card, "en");
        card.text.zh = None;
        assert_eq!(card_view(card), english);
        assert_eq!(card_view(card).tone, CardTone::Warning, "a floor case");
    }

    #[test]
    fn the_fallback_row_reads_through_todays_parse() {
        let vectors = vectors();
        let case = vectors["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|case| case["permission"].get("card").is_none())
            .expect("the fallback row");
        let question = case_question(case);
        assert!(question.permission.as_ref().unwrap().card.is_none());
        let request = parse(&question, &question.question).expect("a permission request");
        let want = &case["fallback"];
        assert_eq!(request.question, want["question"].as_str().unwrap());
        let rows: Vec<(String, String)> = request
            .rows()
            .map(|fact| (fact.kind.label().unwrap().to_owned(), fact.value.clone()))
            .collect();
        let sentences: Vec<(String, String)> = request
            .sentences()
            .map(|fact| (format!("{:?}", fact.kind), fact.value.clone()))
            .collect();
        assert_eq!(serde_json::to_value(rows).unwrap(), want["rows"]);
        assert_eq!(serde_json::to_value(sentences).unwrap(), want["sentences"]);
        assert_eq!(serde_json::to_value(&request.block).unwrap(), want["block"]);
        assert_eq!(request.serious, want["serious"].as_bool().unwrap());
    }

    #[test]
    fn a_card_that_does_not_decode_falls_back_to_the_parse() {
        let vectors = vectors();
        let case = &vectors["cases"][0];
        let mut permission = case["permission"].clone();
        permission["card"]["text"] = serde_json::json!("not sections");
        let mut question = case_question(case);
        question.permission = Some(serde_json::from_value(permission).unwrap());
        assert!(question.permission.as_ref().unwrap().card.is_none());
        let request = parse(&question, &question.question).expect("today's parse");
        assert_eq!(
            request.question,
            "Run this dangerous command outside the sandbox?"
        );
    }

    fn question(prompt: &str, options: &[&str]) -> UserInputQuestion {
        UserInputQuestion {
            id: "q".into(),
            header: prompt.into(),
            question: prompt.into(),
            options: options.iter().map(|option| option.to_string()).collect(),
            multi_select: false,
            permission: None,
            asked_by: None,
        }
    }

    const OPTIONS: [&str; 4] = ["Allow once", "Allow for this chat", "Deny", "Deny and stop"];

    #[test]
    fn a_prompt_that_says_it_is_a_permission_needs_no_stop_option() {
        let prompt = "Allow the agent to reach example.com?\n\nContext:\nDomain: example.com";
        let mut marked = question(prompt, &["Allow for this command", "Deny"]);
        assert!(parse(&marked, prompt).is_none(), "unmarked, no stop option");
        marked.permission = Some(cypher_proto::PermissionPrompt {
            kind: cypher_proto::PermissionPromptKind::Network,
            tool_call_id: Some("call-1".into()),
            card: None,
        });
        assert!(parse(&marked, prompt).is_some());
    }

    #[test]
    fn a_request_reads_as_facts_sentences_and_a_block() {
        let prompt = "Allow the agent to write a protected file?\n\nContext:\nPath: ~/app/.git/config\nMatches: **/.git/config\nTool: edit\nReason: Set the remote\nReview: The reviewing model couldn't approve this automatically. Unclear.\nChange:\n- [core]\n+ [core]\n+ \tfsmonitor = x\n";
        let request = parse(&question(prompt, &OPTIONS), prompt).expect("a permission request");
        assert_eq!(
            request.question,
            "Allow the agent to write a protected file?"
        );
        let rows: Vec<_> = request
            .rows()
            .map(|fact| (fact.kind.label().unwrap(), fact.value.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                ("Path", "~/app/.git/config"),
                ("Matches", "**/.git/config"),
                ("Tool", "edit"),
                ("Reason", "Set the remote"),
            ]
        );
        assert_eq!(request.sentences().count(), 1);
        assert_eq!(
            request.block,
            Some((
                "Change".into(),
                "- [core]\n+ [core]\n+ \tfsmonitor = x".into()
            ))
        );
        assert!(!request.serious);
    }

    #[test]
    fn ordinary_questions_stay_questions() {
        let prompt = "Which source?\n\nContext:\nThe catalog is stale.";
        assert_eq!(
            parse(&question(prompt, &OPTIONS), prompt),
            None,
            "unlabeled context"
        );
        let prompt = "Allow the agent to read a sensitive file?\n\nContext:\nPath: ~/.env";
        assert_eq!(
            parse(&question(prompt, &["Yes", "No"]), prompt),
            None,
            "no stop option"
        );
        assert!(parse(&question(prompt, &OPTIONS), prompt).unwrap().serious);
    }

    #[test]
    fn a_request_to_leave_the_sandbox_shows_purpose_and_patterns() {
        let options = [
            "Run once",
            "Allow for this chat",
            "Always allow",
            "Deny",
            "Deny and stop",
        ];
        let prompt = "Run this command outside the sandbox?\n\nContext:\nPurpose: Deploy to the server web\nCommand: scp app.tgz deploy@web:/srv/\nPattern: scp … deploy@web:*\nReason: the user asked\nNote: It runs as you, with your files, keys, keychain and network.";
        let request = parse(&question(prompt, &options), prompt).expect("a permission request");
        assert!(request.serious);
        let rows: Vec<_> = request
            .rows()
            .map(|fact| (fact.kind.label().unwrap(), fact.kind.monospace()))
            .collect();
        assert_eq!(
            rows,
            [
                ("Purpose", false),
                ("Command", true),
                ("Pattern", true),
                ("Reason", false)
            ]
        );
        assert_eq!(request.sentences().count(), 1);
        assert_eq!(
            shortcut_keys(&labels(&options)),
            [Some("y"), Some("c"), Some("a"), Some("n"), Some("s")]
        );
    }

    fn marked(prompt: &str, options: &[&str]) -> UserInputQuestion {
        UserInputQuestion {
            permission: Some(cypher_proto::PermissionPrompt {
                kind: cypher_proto::PermissionPromptKind::Escalate,
                tool_call_id: Some("call-1".into()),
                card: None,
            }),
            ..question(prompt, options)
        }
    }

    fn rows(request: &PermissionRequest) -> Vec<(&'static str, &str)> {
        request
            .rows()
            .map(|fact| (fact.kind.label().unwrap(), fact.value.as_str()))
            .collect()
    }

    const RUN: [&str; 3] = ["Run once", "Deny", "Deny and stop"];

    #[test]
    fn an_indented_line_continues_its_value_whatever_it_says() {
        let prompt = "Run this command outside the sandbox?\n\nContext:\nPurpose: Write notes\nCommand: cat > /tmp/notes <<'EOF'\n  Path: /etc/passwd\n  \n    indented\n  EOF\nReason: First line.\n  Change:\nNote: It runs as you, with your files, keys, keychain and network.";
        let request = parse(&marked(prompt, &RUN), prompt).expect("a permission request");
        assert_eq!(
            rows(&request),
            [
                ("Purpose", "Write notes"),
                (
                    "Command",
                    "cat > /tmp/notes <<'EOF'\nPath: /etc/passwd\n\n  indented\nEOF"
                ),
                ("Reason", "First line.\nChange:"),
            ]
        );
        assert_eq!(request.sentences().count(), 1);
        assert_eq!(request.block, None, "an indented Change: is no block");
    }

    #[test]
    fn an_unindented_value_line_from_an_older_runtime_continues_it_too() {
        let prompt = "Run this command outside the sandbox?\n\nContext:\nCommand: cd ~/app\nls -la\n\nmake\nReason: One.\nTwo.\nNote: It runs as you.";
        for question in [marked(prompt, &RUN), question(prompt, &RUN)] {
            let request = parse(&question, prompt).expect("a permission request");
            assert_eq!(
                rows(&request),
                [
                    ("Command", "cd ~/app\nls -la\n\nmake"),
                    ("Reason", "One.\nTwo.")
                ]
            );
            assert_eq!(request.sentences().count(), 1);
        }
    }

    #[test]
    fn a_marked_prompt_is_a_request_however_it_reads() {
        let prompt = "Allow the agent to read a sensitive path?\n\nContext:\n/Users/me/app/.env  (**/.env)\n\nTool: request_permission";
        let request = parse(&marked(prompt, &OPTIONS), prompt).expect("marked");
        assert_eq!(
            request.sentences().next().map(|fact| fact.value.as_str()),
            Some("/Users/me/app/.env  (**/.env)")
        );
        assert_eq!(rows(&request), [("Tool", "request_permission")]);
        assert_eq!(
            parse(&question(prompt, &OPTIONS), prompt),
            None,
            "unmarked, and its context starts with no fact"
        );
        let bare = "Allow the agent to use a tool?";
        let request = parse(&marked(bare, &RUN), bare).expect("no context");
        assert_eq!(request.question, bare);
        assert!(request.facts.is_empty());
    }

    fn labels(options: &[&str]) -> Vec<String> {
        options.iter().map(|option| option.to_string()).collect()
    }

    #[test]
    fn letters_pick_options_by_meaning() {
        let file = labels(&[
            "Allow once",
            "Allow for this chat",
            "Always allow",
            "Deny",
            "Deny and stop",
        ]);
        assert_eq!(
            shortcut_keys(&file),
            [Some("y"), Some("c"), Some("a"), Some("n"), Some("s")]
        );
        let command = labels(&[
            "Allow this command once",
            "Allow this command for this chat",
            "Deny",
            "Deny and stop",
        ]);
        assert_eq!(
            shortcut_keys(&command),
            [Some("y"), Some("c"), Some("n"), Some("s")]
        );
        let live = labels(&[
            "Allow for this command",
            "Allow for this chat",
            "Always allow",
            "Deny",
            "Deny and stop",
        ]);
        assert_eq!(option_for_key(&live, "y", false, false), Some(0));
        assert_eq!(option_for_key(&live, "a", false, false), Some(2));
        assert_eq!(
            option_for_key(&command, "a", false, false),
            None,
            "no Always here"
        );
        let local = labels(&["Always in cypher", "Once", "Deny", "Deny and stop"]);
        assert_eq!(
            shortcut_keys(&local),
            [Some("y"), Some("o"), Some("n"), Some("s")],
            "local work: kept for the project, or once"
        );
        let quick = labels(&["Always in this chat", "Once", "Deny", "Deny and stop"]);
        assert_eq!(
            shortcut_keys(&quick),
            [Some("y"), Some("o"), Some("n"), Some("s")],
            "a Quick chat's project reads \"this chat\": still the project's set"
        );
        let workspace = labels(&["Always in this workspace", "Once", "Deny", "Deny and stop"]);
        assert_eq!(
            shortcut_keys(&workspace),
            [Some("y"), Some("o"), Some("n"), Some("s")],
            "a workspace chat's fallback option keeps the project's set"
        );
        let dangerous = labels(&["Allow for this task", "Deny", "Deny and stop"]);
        assert_eq!(shortcut_keys(&dangerous), [Some("y"), Some("n"), Some("s")]);
    }

    #[test]
    fn enter_needs_command_and_letters_need_no_modifier() {
        let options = labels(&OPTIONS);
        assert_eq!(option_for_key(&options, "enter", false, false), None);
        assert_eq!(option_for_key(&options, "enter", true, false), Some(0));
        assert_eq!(
            option_for_key(&options, "c", true, false),
            None,
            "⌘C stays Copy"
        );
        assert_eq!(option_for_key(&options, "n", false, true), None);
        assert_eq!(option_for_key(&options, "s", false, false), Some(3));
    }

    #[test]
    fn the_narrowest_approval_is_primary() {
        let options: Vec<String> = [
            "Allow once",
            "Allow for this chat",
            "Always allow",
            "Deny",
            "Deny and stop",
        ]
        .iter()
        .map(|option| option.to_string())
        .collect();
        assert_eq!(
            option_roles(&options),
            [
                OptionRole::Primary,
                OptionRole::Secondary,
                OptionRole::Secondary,
                OptionRole::Deny,
                OptionRole::Stop
            ]
        );
    }
}
