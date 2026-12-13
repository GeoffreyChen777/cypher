//! The detail a live plan's chip shows next to its label (`Tasks`, the tool
//! catalogue's, protocol/vectors/tool-display-v1.json), from
//! `protocol/vectors/todo-chip-v1.json` (compiled in), so the desktop, the
//! terminal and iOS (`TodoChip.swift`, which carries the same file) say the
//! same thing for the same list.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde::Deserialize;

use crate::TodoItem;

const TABLE_JSON: &str = include_str!("../../../../protocol/vectors/todo-chip-v1.json");

#[derive(Deserialize)]
struct Table {
    forms: Vec<Form>,
}

#[derive(Deserialize)]
struct Form {
    /// Counts that must equal the given number (`done`, `total`, `remaining`).
    when: BTreeMap<String, usize>,
    text: String,
}

static TABLE: LazyLock<Table> =
    LazyLock::new(|| serde_json::from_str(TABLE_JSON).expect("todo-chip-v1.json parses"));

/// The chip detail for a todo list: the table's first form whose `when` holds.
pub fn todo_chip_text(items: &[TodoItem]) -> String {
    let done = items.iter().filter(|item| item.done).count();
    let total = items.len();
    let counts = [
        ("done", done),
        ("total", total),
        ("remaining", total - done),
    ];
    let count = |name: &str| counts.iter().find(|(key, _)| *key == name).map(|(_, n)| *n);
    TABLE
        .forms
        .iter()
        .find(|form| {
            form.when
                .iter()
                .all(|(key, want)| count(key) == Some(*want))
        })
        .map(|form| {
            counts.iter().fold(form.text.clone(), |text, (key, n)| {
                text.replace(&format!("{{{key}}}"), &n.to_string())
            })
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    struct Vectors {
        cases: Vec<Case>,
    }

    #[derive(Deserialize)]
    struct Case {
        name: String,
        items: Vec<TodoItem>,
        text: String,
    }

    #[test]
    fn todo_chip_vectors() {
        let vectors: Vectors = serde_json::from_str(TABLE_JSON).unwrap();
        assert!(vectors.cases.len() >= 4);
        for case in &vectors.cases {
            assert_eq!(todo_chip_text(&case.items), case.text, "{}", case.name);
        }
    }

    #[test]
    fn every_form_names_known_counts_and_the_last_always_holds() {
        for form in &TABLE.forms {
            for key in form.when.keys() {
                assert!(
                    ["done", "total", "remaining"].contains(&key.as_str()),
                    "{key}"
                );
            }
        }
        assert!(TABLE.forms.last().is_some_and(|form| form.when.is_empty()));
    }
}
