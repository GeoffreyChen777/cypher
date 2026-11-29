//! Settings → Commands → Your commands (docs/design/commands.md §5.4, §5.5):
//! the owner's custom commands — Cypher prompt templates that run in every
//! chat on every runtime — listed, edited and deleted here, and this
//! device's Claude Code and Pi command files shown read-only with Import.
//!
//! The commands are registry rows synced to every device, so this page asks
//! its own engine (any device writes them); the files are this device's.
//! Import is a one-time copy: it opens the editor filled from the file.

use cypher_proto::{CommandFile, CommandScope, CustomCommand, command_templates};
use cypher_rpc::methods;
use gpui::{
    AnyElement, Context, Entity, Render, SharedString, Subscription, Task, Window, div, prelude::*,
    px,
};

use super::widgets;
use crate::kit::popover::{self, Loadable};
use crate::kit::theme::Theme;
use crate::state::AppState;
use crate::widgets::text_input::{TextInput, TextInputEvent};

/// The placeholder help under the prompt field (Pi's template rules).
pub const PLACEHOLDER_HELP: &str = "$1, $2 … one argument each · $@ or $ARGUMENTS all of them · \
     ${1:-text} a default · ${@:2} from the second on. Quote an argument to keep its spaces.";

/// What a source of command files is called on this page.
pub fn source_label(file: &CommandFile) -> String {
    let source = match file.source.as_str() {
        "claude" => "Claude Code",
        "pi" => "Pi prompt",
        "pi-skill" => "Pi skill",
        other => other,
    };
    let place = if file.place == "project" {
        "project"
    } else {
        "yours"
    };
    format!("{source} · {place}")
}

/// The scope's label: every chat, or the project's name.
pub fn scope_label(scope: &CommandScope, project_name: impl Fn(&str) -> Option<String>) -> String {
    match scope {
        CommandScope::You => "Every chat".into(),
        CommandScope::Project(space) => {
            project_name(space).unwrap_or_else(|| "A removed project".into())
        }
    }
}

/// The editor's draft as `SaveCustomCommand` takes it.
pub fn draft_params(
    previous_id: Option<&str>,
    name: &str,
    description: &str,
    hint: &str,
    body: &str,
    scope: &CommandScope,
) -> serde_json::Value {
    let mut command = serde_json::json!({
        "name": name.trim(),
        "description": description.trim(),
        "body": body,
        "scope": scope,
    });
    if !hint.trim().is_empty() {
        command["argumentHint"] = hint.trim().into();
    }
    let mut params = serde_json::json!({ "command": command });
    if let Some(id) = previous_id {
        params["previousId"] = id.into();
    }
    params
}

struct Editor {
    previous_id: Option<String>,
    name: Entity<TextInput>,
    description: Entity<TextInput>,
    hint: Entity<TextInput>,
    body: Entity<TextInput>,
    sample: Entity<TextInput>,
    scope: CommandScope,
    /// What an import left out of the file.
    note: Option<String>,
    _subscriptions: Vec<Subscription>,
}

pub struct CustomCommandsControl {
    state: Entity<AppState>,
    commands: Loadable<Vec<CustomCommand>>,
    files: Loadable<Vec<CommandFile>>,
    files_open: bool,
    editor: Option<Editor>,
    confirm_delete: Option<String>,
    busy: bool,
    error: Option<String>,
    task: Option<Task<()>>,
    files_task: Option<Task<()>>,
}

impl CustomCommandsControl {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let mut control = Self {
            state,
            commands: Loadable::Idle,
            files: Loadable::Idle,
            files_open: false,
            editor: None,
            confirm_delete: None,
            busy: false,
            error: None,
            task: None,
            files_task: None,
        };
        control.load(cx);
        control
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        if !matches!(self.commands, Loadable::Ready(_)) {
            self.commands = Loadable::Loading;
        }
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(methods::LIST_CUSTOM_COMMANDS, serde_json::json!({}))
                .await;
            this.update(cx, |control, cx| {
                control.commands = match result {
                    Ok(value) => match serde_json::from_value::<Vec<CustomCommand>>(value) {
                        Ok(commands) => Loadable::Ready(commands),
                        Err(error) => Loadable::Error(error.to_string()),
                    },
                    Err(error) => Loadable::Error(error.to_string()),
                };
                cx.notify();
            })
            .ok();
        }));
    }

    fn load_files(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        self.files = Loadable::Loading;
        self.files_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(methods::LIST_COMMAND_FILES, serde_json::json!({}))
                .await;
            this.update(cx, |control, cx| {
                control.files = match result {
                    Ok(value) => match serde_json::from_value::<Vec<CommandFile>>(value) {
                        Ok(files) => Loadable::Ready(files),
                        Err(error) => Loadable::Error(error.to_string()),
                    },
                    Err(error) => Loadable::Error(error.to_string()),
                };
                cx.notify();
            })
            .ok();
        }));
    }

    fn open_editor(
        &mut self,
        previous_id: Option<String>,
        fill: [String; 4],
        scope: CommandScope,
        note: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let [name, description, hint, body] = fill;
        let field = |placeholder: &'static str, text: String, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut input = TextInput::settings_field(placeholder, false, cx);
                input.set_text(text, cx);
                input
            })
        };
        let name_input = field("review", name, cx);
        let description_input = field("What it does, shown in the / menu", description, cx);
        let hint_input = field("file [focus]", hint, cx);
        let sample_input = field("Sample arguments for the preview", String::new(), cx);
        let body_input = cx.new(|cx| {
            let mut input = TextInput::settings_prompt_field("Review $1 for ${2:-bugs}…", cx);
            input.set_text(body, cx);
            input
        });
        let subscriptions = [
            &name_input,
            &description_input,
            &hint_input,
            &sample_input,
            &body_input,
        ]
        .into_iter()
        .map(|input| {
            cx.subscribe(input, |control: &mut Self, _, event, cx| {
                if matches!(event, TextInputEvent::Edited) {
                    control.error = None;
                    cx.notify();
                }
            })
        })
        .collect();
        self.editor = Some(Editor {
            previous_id,
            name: name_input,
            description: description_input,
            hint: hint_input,
            body: body_input,
            sample: sample_input,
            scope,
            note,
            _subscriptions: subscriptions,
        });
        self.error = None;
        cx.notify();
    }

    fn edit(&mut self, command: &CustomCommand, cx: &mut Context<Self>) {
        self.open_editor(
            Some(command.id.clone()),
            [
                command.name.clone(),
                command.description.clone(),
                command.argument_hint.clone().unwrap_or_default(),
                command.body.clone(),
            ],
            command.scope.clone(),
            None,
            cx,
        );
    }

    fn import(&mut self, file: &CommandFile, cx: &mut Context<Self>) {
        let note = (!file.dropped.is_empty())
            .then(|| format!("Import leaves out {}.", file.dropped.join(", ")));
        self.open_editor(
            None,
            [
                file.name.clone(),
                file.description.clone(),
                file.argument_hint.clone().unwrap_or_default(),
                file.body.clone(),
            ],
            CommandScope::You,
            note,
            cx,
        );
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &self.editor else {
            return;
        };
        if self.busy {
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        let params = draft_params(
            editor.previous_id.as_deref(),
            editor.name.read(cx).text(),
            editor.description.read(cx).text(),
            editor.hint.read(cx).text(),
            editor.body.read(cx).text(),
            &editor.scope,
        );
        self.busy = true;
        self.error = None;
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(methods::SAVE_CUSTOM_COMMAND, params)
                .await;
            this.update(cx, |control, cx| {
                control.busy = false;
                match result {
                    Ok(_) => {
                        control.editor = None;
                        control.load(cx);
                    }
                    Err(error) => control.error = Some(error.to_string()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn delete(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        self.confirm_delete = None;
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    methods::DELETE_CUSTOM_COMMAND,
                    serde_json::json!({ "id": id }),
                )
                .await;
            this.update(cx, |control, cx| {
                if let Err(error) = result {
                    control.error = Some(error.to_string());
                }
                control.load(cx);
                cx.notify();
            })
            .ok();
        }));
    }

    fn project_name(&self, space: &str, cx: &Context<Self>) -> Option<String> {
        self.state
            .read(cx)
            .space_row(space)
            .map(|space| space.display_name().to_owned())
    }

    fn command_row(
        &self,
        command: &CustomCommand,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = command.id.clone();
        let confirming = self.confirm_delete.as_deref() == Some(id.as_str());
        let scope = scope_label(&command.scope, |space| self.project_name(space, cx));
        let detail = if command.description.is_empty() {
            scope
        } else {
            format!("{} · {scope}", command.description)
        };
        let edit_command = command.clone();
        let delete_id = id.clone();
        let ask_id = id.clone();
        div()
            .border_t_1()
            .border_color(theme.border)
            .px(px(20.0))
            .py(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(widgets::row_title(
                        theme,
                        match &command.argument_hint {
                            Some(hint) => format!("/{} {hint}", command.name),
                            None => format!("/{}", command.name),
                        },
                    ))
                    .child(
                        div()
                            .mt(px(3.0))
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(theme.text_muted.opacity(0.65))
                            .child(SharedString::from(detail)),
                    ),
            )
            .child(
                popover::btn_ghost(theme, "Edit", format!("custom-edit-{id}"))
                    .id(SharedString::from(format!("custom-edit-{id}")))
                    .on_click(
                        cx.listener(move |control, _, _, cx| control.edit(&edit_command, cx)),
                    ),
            )
            .child(if confirming {
                popover::btn_danger(theme, "Delete")
                    .id(SharedString::from(format!("custom-delete-confirm-{id}")))
                    .on_click(
                        cx.listener(move |control, _, _, cx| control.delete(delete_id.clone(), cx)),
                    )
                    .into_any_element()
            } else {
                popover::btn_ghost(theme, "Delete…", format!("custom-delete-{id}"))
                    .id(SharedString::from(format!("custom-delete-{id}")))
                    .on_click(cx.listener(move |control, _, _, cx| {
                        control.confirm_delete = Some(ask_id.clone());
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .into_any_element()
    }

    fn field(theme: &Theme, label: &'static str, input: &Entity<TextInput>) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(widgets::field_label(theme, label))
            .child(
                div()
                    .w_full()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(theme.border_strong)
                    .bg(theme.input_glass_bg())
                    .child(input.clone()),
            )
    }

    fn editor_card(&self, editor: &Editor, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut scopes = vec![CommandScope::You];
        scopes.extend(
            self.state
                .read(cx)
                .spaces_sorted()
                .into_iter()
                .map(|space| CommandScope::Project(space.id.clone())),
        );
        let preview =
            command_templates::expand(editor.body.read(cx).text(), editor.sample.read(cx).text());
        let title = if editor.previous_id.is_some() {
            "Edit command"
        } else {
            "New command"
        };
        widgets::section_card(theme)
            .child(
                div()
                    .px(px(20.0))
                    .py(px(16.0))
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .child(widgets::row_title(theme, title))
                    .when_some(editor.note.clone(), |el, note| {
                        el.child(widgets::warning_strip(theme, note))
                    })
                    .child(Self::field(theme, "Name", &editor.name))
                    .child(Self::field(theme, "Description", &editor.description))
                    .child(Self::field(theme, "Argument hint", &editor.hint))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(widgets::field_label(theme, "Where"))
                            .child(div().flex().flex_row().flex_wrap().gap(px(6.0)).children(
                                scopes.into_iter().map(|scope| {
                                    let selected = scope == editor.scope;
                                    let label =
                                        scope_label(&scope, |space| self.project_name(space, cx));
                                    let key = match &scope {
                                        CommandScope::You => "you".to_owned(),
                                        CommandScope::Project(space) => space.clone(),
                                    };
                                    div()
                                        .id(SharedString::from(format!("custom-scope-{key}")))
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .rounded(px(999.0))
                                        .border_1()
                                        .border_color(if selected {
                                            theme.text
                                        } else {
                                            theme.border_strong
                                        })
                                        .text_size(px(12.0))
                                        .text_color(if selected {
                                            theme.text
                                        } else {
                                            theme.text_muted
                                        })
                                        .cursor_pointer()
                                        .child(SharedString::from(label))
                                        .on_click(cx.listener(move |control, _, _, cx| {
                                            if let Some(editor) = &mut control.editor {
                                                editor.scope = scope.clone();
                                            }
                                            cx.notify();
                                        }))
                                }),
                            )),
                    )
                    .child(Self::field(theme, "Prompt", &editor.body))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .line_height(px(16.0))
                            .text_color(theme.text_muted)
                            .child(PLACEHOLDER_HELP),
                    )
                    .child(Self::field(theme, "Preview with", &editor.sample))
                    .child(
                        div()
                            .px(px(10.0))
                            .py(px(8.0))
                            .rounded(px(8.0))
                            .bg(crate::kit::theme::ink(0.03))
                            .text_size(px(12.0))
                            .line_height(px(17.0))
                            .text_color(theme.text_muted)
                            .child(SharedString::from(if preview.is_empty() {
                                "The prompt the agent gets shows here.".to_owned()
                            } else {
                                preview
                            })),
                    )
                    .children(
                        self.error
                            .clone()
                            .map(|error| widgets::error_strip(theme, error)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap(px(8.0))
                            .child(
                                popover::btn_ghost(theme, "Cancel", "custom-cancel")
                                    .id("custom-cancel")
                                    .on_click(cx.listener(|control, _, _, cx| {
                                        control.editor = None;
                                        control.error = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                popover::btn_primary(
                                    theme,
                                    if self.busy { "Saving…" } else { "Save" },
                                )
                                .id("custom-save")
                                .when(self.busy, |el| el.opacity(0.45))
                                .on_click(cx.listener(|control, _, _, cx| control.save(cx))),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn files_card(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let header = div()
            .id("custom-files-toggle")
            .px(px(20.0))
            .py(px(12.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .cursor_pointer()
            .on_click(cx.listener(|control, _, _, cx| {
                control.files_open = !control.files_open;
                if control.files_open && !matches!(control.files, Loadable::Ready(_)) {
                    control.load_files(cx);
                }
                cx.notify();
            }))
            .child(
                crate::kit::icons::icon(if self.files_open {
                    crate::kit::icons::ALT_ARROW_DOWN
                } else {
                    crate::kit::icons::ALT_ARROW_RIGHT
                })
                .size(px(14.0))
                .text_color(theme.text_muted),
            )
            .child(
                div()
                    .flex_1()
                    .text_size(px(12.5))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.text_muted)
                    .child("Command files on this device"),
            );
        let mut card = widgets::section_card(theme).mt(px(12.0)).child(header);
        if self.files_open {
            card = card.child(match &self.files {
                Loadable::Ready(files) if files.is_empty() => div()
                    .border_t_1()
                    .border_color(theme.border)
                    .px(px(20.0))
                    .py(px(10.0))
                    .text_size(px(12.0))
                    .text_color(theme.text_muted)
                    .child(
                        "No ~/.claude/commands, Pi prompts or skills here, nor in this device's projects.",
                    )
                    .into_any_element(),
                Loadable::Ready(files) => div()
                    .children(files.iter().enumerate().map(|(ix, file)| {
                        let importable = file.problem.is_none()
                            || file.problem.as_deref().is_some_and(|p| p.contains("pick another"));
                        let detail = match &file.problem {
                            Some(problem) => format!("{} · {problem}", source_label(file)),
                            None => format!("{} · {}", source_label(file), file.path),
                        };
                        let picked = file.clone();
                        div()
                            .border_t_1()
                            .border_color(theme.border)
                            .px(px(20.0))
                            .py(px(10.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(widgets::row_title(theme, format!("/{}", file.name)))
                                    .child(
                                        div()
                                            .mt(px(3.0))
                                            .truncate()
                                            .text_size(px(11.5))
                                            .text_color(theme.text_muted.opacity(0.65))
                                            .child(SharedString::from(detail)),
                                    ),
                            )
                            .when(importable, |el| {
                                el.child(
                                    popover::btn_ghost(theme, "Import", format!("custom-import-{ix}"))
                                        .id(SharedString::from(format!("custom-import-{ix}")))
                                        .on_click(cx.listener(move |control, _, _, cx| {
                                            control.import(&picked, cx)
                                        })),
                                )
                            })
                    }))
                    .into_any_element(),
                Loadable::Error(error) => div()
                    .border_t_1()
                    .border_color(theme.border)
                    .px(px(20.0))
                    .py(px(10.0))
                    .child(widgets::error_strip(theme, error.clone()))
                    .into_any_element(),
                _ => div()
                    .border_t_1()
                    .border_color(theme.border)
                    .px(px(20.0))
                    .py(px(10.0))
                    .text_size(px(12.0))
                    .text_color(theme.text_muted)
                    .child("Looking for command files…")
                    .into_any_element(),
            });
        }
        card.into_any_element()
    }
}

impl Render for CustomCommandsControl {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let header = div()
            .px(px(20.0))
            .py(px(14.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(14.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.text)
                            .child("Your commands"),
                    )
                    .child(
                        div()
                            .mt(px(3.0))
                            .text_size(px(12.0))
                            .text_color(theme.text_muted)
                            .child(
                                "Your own /commands: a prompt with arguments, in every chat on every runtime. Synced to all your devices.",
                            ),
                    ),
            )
            .when(self.editor.is_none(), |el| {
                el.child(
                    popover::btn_primary(&theme, "New command")
                        .id("custom-new")
                        .flex_none()
                        .on_click(cx.listener(|control, _, _, cx| {
                            control.open_editor(None, Default::default(), CommandScope::You, None, cx)
                        })),
                )
            });
        let mut card = widgets::section_card(&theme).child(header);
        match self.commands.clone() {
            Loadable::Ready(commands) => {
                for command in &commands {
                    card = card.child(self.command_row(command, &theme, cx));
                }
                if commands.is_empty() {
                    card = card.child(
                        div()
                            .border_t_1()
                            .border_color(theme.border)
                            .px(px(20.0))
                            .py(px(10.0))
                            .text_size(px(12.0))
                            .text_color(theme.text_muted)
                            .child("None yet. Make one, or import a command file below."),
                    );
                }
            }
            Loadable::Error(error) => {
                card = card.child(
                    div()
                        .border_t_1()
                        .border_color(theme.border)
                        .px(px(20.0))
                        .py(px(10.0))
                        .child(widgets::error_strip(&theme, error)),
                );
            }
            _ => {}
        }
        let editor = self
            .editor
            .as_ref()
            .map(|editor| self.editor_card(editor, &theme, cx));
        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .mb(px(24.0))
            .child(card)
            .children(editor)
            .when(self.editor.is_none(), |el| {
                el.children(
                    self.error
                        .clone()
                        .map(|error| widgets::error_strip(&theme, error)),
                )
            })
            .child(self.files_card(&theme, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_editor_sends_the_draft_as_save_takes_it() {
        let params = draft_params(
            Some("you:old"),
            " review ",
            " Review a file ",
            " ",
            "Review $1",
            &CommandScope::Project("s1".into()),
        );
        assert_eq!(
            params,
            serde_json::json!({
                "previousId": "you:old",
                "command": { "name": "review", "description": "Review a file", "body": "Review $1",
                             "scope": { "project": "s1" } },
            })
        );
        let params = draft_params(None, "x", "", "file", "b", &CommandScope::You);
        assert_eq!(params["command"]["argumentHint"], "file");
        assert_eq!(params["command"]["scope"], "you");
        assert!(params.get("previousId").is_none());
    }

    #[test]
    fn labels() {
        let file = CommandFile {
            source: "claude".into(),
            place: "project".into(),
            path: "/p/.claude/commands/x.md".into(),
            name: "x".into(),
            description: String::new(),
            argument_hint: None,
            body: "b".into(),
            dropped: vec![],
            problem: None,
        };
        assert_eq!(source_label(&file), "Claude Code · project");
        assert_eq!(scope_label(&CommandScope::You, |_| None), "Every chat");
        assert_eq!(
            scope_label(&CommandScope::Project("s".into()), |_| Some(
                "cypher".into()
            )),
            "cypher"
        );
        // The preview is the host's expansion.
        assert_eq!(
            command_templates::expand("Review $1 for ${2:-bugs}", "a.ts"),
            "Review a.ts for bugs"
        );
    }
}
