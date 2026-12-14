//! Whether a message is a slash command — the one rule the desktop (its
//! transcript and composer, `cypher-ui`'s `slash_command`), the Pi harness's
//! fork alignment (`cypher-harness` `pi::fork::is_command_prompt`) and iOS
//! (`SlashCommandText.swift`) share, pinned by
//! `protocol/vectors/slash-commands-v1.json`.
//!
//! A message runs as a command only when its first token (after leading
//! whitespace) is `/name` and the chat's host offers `name` for its harness.
//! Without that list (not loaded, a harness that lists none, or a caller that
//! has none) the strict shape rule of [`command_shaped`] stands in, so a path
//! (`/tmp/x is broken`), a URL, `//`, a lone `/` or non-ASCII text is never a
//! command.

/// The leading `/command` token of `text` when the message runs as a slash
/// command, else `None`. `known` is whether the chat's host offers a name
/// (`None`: no list, then the shape rule decides).
pub fn slash_command<'a>(text: &'a str, known: Option<&dyn Fn(&str) -> bool>) -> Option<&'a str> {
    let token = text.split_whitespace().next()?;
    let name = token.strip_prefix('/')?;
    match known {
        Some(offers) => offers(name),
        None => command_shaped(name),
    }
    .then_some(token)
}

/// The fallback rule: an ASCII letter, then ASCII letters, digits, `_`, `:`
/// or `-` — what pi's commands, skills (`skill:name`) and prompt templates
/// look like, and never a path, a URL or prose.
pub fn command_shaped(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct Vectors {
        version: u32,
        cases: Vec<Case>,
    }

    #[derive(serde::Deserialize)]
    struct Case {
        name: String,
        text: String,
        commands: Option<Vec<String>>,
        expect: Option<String>,
    }

    #[test]
    fn shared_vectors() {
        let vectors: Vectors = serde_json::from_str(include_str!(
            "../../../protocol/vectors/slash-commands-v1.json"
        ))
        .unwrap();
        assert_eq!(vectors.version, 1);
        assert!(vectors.cases.len() >= 30);
        for case in &vectors.cases {
            // An empty list counts as none (the desktop's `CommandNames::is_empty`).
            let names = case.commands.as_ref().filter(|names| !names.is_empty());
            let offers = |name: &str| names.is_some_and(|names| names.iter().any(|n| n == name));
            let known: Option<&dyn Fn(&str) -> bool> =
                names.map(|_| &offers as &dyn Fn(&str) -> bool);
            assert_eq!(
                slash_command(&case.text, known),
                case.expect.as_deref(),
                "{}",
                case.name
            );
        }
    }
}
