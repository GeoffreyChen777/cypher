//! Custom commands' argument rules (docs/design/commands.md §5.2, step 4
//! notes: here rather than in the engine so the desktop editor's preview
//! expands exactly as the host will): Pi's
//! prompt templates exactly (`@earendil-works/pi-coding-agent`
//! `dist/core/prompt-templates.js`, `parseCommandArgs` and `substituteArgs`),
//! so a template behaves the same as a Cypher command on any runtime and as
//! a Pi prompt file. `protocol/vectors/command-templates-v1.json` pins the
//! two; `pi-runtime/tools/command-templates.staged.test.mjs` runs the same
//! vector against the staged Pi's own functions.
//!
//! Positions count UTF-16 code units where JavaScript does (`args[i]`
//! indexing is by argument, so this matters nowhere); whitespace is
//! JavaScript's `\s`.

/// JavaScript's `\s` (ECMAScript WhiteSpace + LineTerminator).
fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// Pi's `parseCommandArgs`: bash-style splitting where a quote opens only at
/// the start of an argument, `\"` inside a `"…"` keeps the quote, a quoted
/// empty string is an argument, and an unclosed quote is read as text.
pub fn parse_command_args(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut args = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut in_quote: Option<char> = None;
    let mut quote_start = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if let Some(quote) = in_quote {
            if c == '\\' && chars.get(i + 1) == Some(&quote) {
                current.push(quote);
                i += 1;
            } else if c == quote {
                in_quote = None;
            } else {
                current.push(c);
            }
        } else if (c == '"' || c == '\'') && !has_token {
            in_quote = Some(c);
            quote_start = i;
            has_token = true;
        } else if js_space(c) {
            if has_token {
                args.push(std::mem::take(&mut current));
                has_token = false;
            }
        } else {
            current.push(c);
            has_token = true;
        }
        if in_quote.is_some() && i == chars.len() - 1 {
            // Unclosed: the quote is text, and the rest is read again.
            in_quote = None;
            current = chars[quote_start].to_string();
            i = quote_start;
        }
        i += 1;
    }
    if has_token {
        args.push(current);
    }
    args
}

/// Pi's `substituteArgs`: `$1…`, `$@`/`$ARGUMENTS`, `${N:-default}`,
/// `${@:-default}`/`${ARGUMENTS:-default}`, `${@:N}`, `${@:N:L}`; one pass
/// over the template, so arguments are never substituted again.
pub fn substitute_args(content: &str, args: &[String]) -> String {
    let all = args.join(" ");
    let bytes = content.as_bytes();
    let mut out = String::with_capacity(content.len());
    let mut i = 0usize;
    let mut copied = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'$' {
            i += 1;
            continue;
        }
        if let Some((end, value)) = placeholder(content, i, args, &all) {
            out.push_str(&content[copied..i]);
            out.push_str(&value);
            i = end;
            copied = end;
        } else {
            i += 1;
        }
    }
    out.push_str(&content[copied..]);
    out
}

/// ASCII digits from `at`: their end.
fn digits(text: &str, at: usize) -> usize {
    at + text[at..].bytes().take_while(u8::is_ascii_digit).count()
}

/// The placeholder starting at the `$` at `at`, as Pi's regex alternatives
/// try it (in order): `${(\d+|ARGUMENTS|@):-([^}]*)}`, `${@:(\d+)(?::(\d+))?}`,
/// `$(ARGUMENTS|@|\d+)`. Returns its end and replacement.
fn placeholder(text: &str, at: usize, args: &[String], all: &str) -> Option<(usize, String)> {
    let rest = &text[at + 1..];
    let start = at + 1;
    if rest.starts_with('{') {
        let inner = start + 1;
        // 1. ${N:-default} / ${@:-default} / ${ARGUMENTS:-default}
        let target_end = if text[inner..].starts_with("ARGUMENTS") {
            Some(inner + "ARGUMENTS".len())
        } else if text[inner..].starts_with('@') {
            Some(inner + 1)
        } else {
            let end = digits(text, inner);
            (end > inner).then_some(end)
        };
        if let Some(target_end) = target_end
            && text[target_end..].starts_with(":-")
        {
            let default_start = target_end + 2;
            if let Some(close) = text[default_start..].find('}') {
                let target = &text[inner..target_end];
                let default = &text[default_start..default_start + close];
                let value = if target == "@" || target == "ARGUMENTS" {
                    all.to_owned()
                } else {
                    nth(args, target)
                };
                let end = default_start + close + 1;
                return Some((
                    end,
                    if value.is_empty() {
                        default.into()
                    } else {
                        value
                    },
                ));
            }
        }
        // 2. ${@:N} / ${@:N:L}
        if text[inner..].starts_with("@:") {
            let n_start = inner + 2;
            let n_end = digits(text, n_start);
            if n_end > n_start {
                let mut end = n_end;
                let mut length = None;
                if text[end..].starts_with(':') {
                    let l_end = digits(text, end + 1);
                    if l_end > end + 1 {
                        length = Some(&text[end + 1..l_end]);
                        end = l_end;
                    }
                }
                if text[end..].starts_with('}') {
                    let first = parse_index(&text[n_start..n_end]).saturating_sub(1);
                    let from = first.min(args.len());
                    let slice = match length {
                        Some(length) => {
                            let length = parse_index(length);
                            &args[from..from.saturating_add(length).min(args.len())]
                        }
                        None => &args[from..],
                    };
                    return Some((end + 1, slice.join(" ")));
                }
            }
        }
        return None;
    }
    // 3. $ARGUMENTS / $@ / $N
    if rest.starts_with("ARGUMENTS") {
        return Some((start + "ARGUMENTS".len(), all.to_owned()));
    }
    if rest.starts_with('@') {
        return Some((start + 1, all.to_owned()));
    }
    let end = digits(text, start);
    (end > start).then(|| (end, nth(args, &text[start..end])))
}

/// `parseInt` of a digit run, saturating (a huge index is past every argument).
fn parse_index(digits: &str) -> usize {
    digits.parse::<usize>().unwrap_or(usize::MAX)
}

/// Argument `n` (1-based, as text); empty when missing (`$0` too: JavaScript's
/// `args[-1]` is undefined).
fn nth(args: &[String], n: &str) -> String {
    parse_index(n)
        .checked_sub(1)
        .and_then(|index| args.get(index))
        .cloned()
        .unwrap_or_default()
}

/// A custom command's expansion for the text after its name (Pi's
/// `expandPromptTemplate` once the name matched).
pub fn expand(body: &str, args_text: &str) -> String {
    substitute_args(body, &parse_command_args(args_text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct Vectors {
        version: u32,
        parse: Vec<ParseCase>,
        substitute: Vec<SubstituteCase>,
        expand: Vec<ExpandCase>,
    }

    #[derive(serde::Deserialize)]
    struct ExpandCase {
        body: String,
        args: String,
        expect: String,
    }

    #[derive(serde::Deserialize)]
    struct ParseCase {
        input: String,
        expect: Vec<String>,
    }

    #[derive(serde::Deserialize)]
    struct SubstituteCase {
        template: String,
        args: Vec<String>,
        expect: String,
    }

    #[test]
    fn matches_the_vector() {
        let vectors: Vectors = serde_json::from_str(include_str!(
            "../../../protocol/vectors/command-templates-v1.json"
        ))
        .unwrap();
        assert_eq!(vectors.version, 1);
        for case in &vectors.parse {
            assert_eq!(
                parse_command_args(&case.input),
                case.expect,
                "parse {:?}",
                case.input
            );
        }
        for case in &vectors.substitute {
            assert_eq!(
                substitute_args(&case.template, &case.args),
                case.expect,
                "substitute {:?} {:?}",
                case.template,
                case.args
            );
        }
        for case in &vectors.expand {
            assert_eq!(
                expand(&case.body, &case.args),
                case.expect,
                "expand {:?}",
                case.body
            );
        }
    }
}
