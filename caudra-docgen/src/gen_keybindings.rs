use caudra_ui::keybindings::{
    ALT_SEP, KEYBINDS, KeyLabel, KeybindContext, LEADER_PREFIX, all_contexts,
};

use crate::page_header;

const TEXT_FIELDS_INTRO: &str = r#"The composer, filters, forms, prompts, `/btw`, and workbench fields share these bindings unless a local binding takes precedence.

- `/btw` uses `Ctrl+Y` to copy the answer. In the permissions picker, `Ctrl+E` edits, `Ctrl+K` revokes, and `Ctrl+Y` copies a rule.
- `Home` and `End` move within a list filter. `Ctrl+Home` and `Ctrl+End` select the first and last items.
- `Ctrl+Z` undoes an edit without suspending Caudra. `Super+Z` also undoes. `Ctrl+Shift+Z` and `Super+Shift+Z` redo. `Super` needs terminal support such as the kitty keyboard protocol.
- In the composer, one undo reverses completion or clearing with `Ctrl+C`. Undo restores deleted paste chips with their text but excludes attached images.
- Terminal paste goes to the focused field. Masked fields such as API keys block select all, copy, and cut.

"#;

const MAIN_CONTEXTS: &[KeybindContext] = &[
    KeybindContext::General,
    KeybindContext::Editing,
    KeybindContext::TextFields,
    KeybindContext::PasteEditor,
    KeybindContext::ImageViewer,
    KeybindContext::Review,
    KeybindContext::Streaming,
    KeybindContext::FormInput,
    KeybindContext::Picker,
    KeybindContext::Docs,
    KeybindContext::Changelog,
    KeybindContext::Workbench,
];

fn label_str(label: KeyLabel) -> String {
    label
        .parts()
        .map(|part| format!("`{part}`"))
        .collect::<Vec<_>>()
        .join(ALT_SEP)
}

fn write_table_2col(out: &mut String, rows: &[(String, String)]) {
    out.push_str("| Key | Action |\n|-----|--------|\n");
    for (key, desc) in rows {
        out.push_str(&format!("| {key} | {desc} |\n"));
    }
}

fn write_section(out: &mut String, ctx: KeybindContext) {
    out.push_str(&format!("\n## {}\n\n", ctx.label()));
    if ctx == KeybindContext::TextFields {
        out.push_str(TEXT_FIELDS_INTRO);
    }

    let rows: Vec<_> = KEYBINDS
        .iter()
        .filter(|kb| kb.context == ctx)
        .map(|kb| (label_str(kb.label), kb.description.to_string()))
        .collect();

    if !rows.is_empty() {
        write_table_2col(out, &rows);
    }
}

fn write_leader(out: &mut String) {
    out.push_str(&format!(
        "`{}` starts a two-key chord and waits for the second key.\n\n\
         - Hold the leader to list available chords. Click one to run it. `Esc` or a click outside cancels.\n\
         - Every default chord works on any terminal. Caudra ships no `Alt` defaults, because macOS sends `Option` to the input method rather than reporting it as `Alt`.\n\
         - `F1` lists bindings. Press `/` to filter by key, action, or section. The list shows modifiers as \
         `⌃` (`Ctrl`), `⇧` (`Shift`), `⌥` (`Alt`), and `⌘` (`Super`), and the filter accepts either spelling.\n",
        LEADER_PREFIX
    ));
}

fn write_focus(out: &mut String) {
    out.push_str("\n## Focus\n\n");
    out.push_str(
        r#"Keyboard focus determines what `PageUp`, `PageDown`, `Home`, and `End` control.

| Focus | `Home` and `End` | `PageUp` and `PageDown` |
| --- | --- | --- |
| Composer | Move the text cursor | Scroll a long draft. If it fits, scroll and focus the transcript. |
| Transcript | Jump to the start or end of chat | Scroll the transcript |
| Modal | Navigate the modal | Navigate the modal |

- Click the transcript or composer to focus it. Typing or `Esc` returns focus to the composer. `Ctrl+U`, `Ctrl+G`, and `Ctrl+X b` scroll the transcript regardless of focus.
- The wheel scrolls under the pointer without changing focus. Hold `Alt` for four times the distance.
- Middle-click to start automatic scrolling. Move farther from the mark to speed up. Middle-click again or use another control to stop.
- Drag any scrollbar thumb or press the track to move the thumb there and drag. Hold `Alt` for one eighth of the distance. The transcript bar identifies the message under the thumb. `ui.scrollbar = false` hides bars and disables dragging.

Wide modal content adds a horizontal scrollbar. Drag it, scroll sideways, or press `Shift+Left` or `Shift+Right` for one table column. Each arrow moves half a screen and dims at its limit. Android terminals ignore sideways swipes, so tap an arrow or just above it.
"#,
    );
}

fn write_context_specific(out: &mut String) {
    let child_binds: Vec<_> = KEYBINDS
        .iter()
        .filter(|kb| kb.context.parent().is_some())
        .collect();

    if child_binds.is_empty() {
        return;
    }

    out.push_str("\n## Context-Specific\n\n");
    out.push_str("These pickers add bindings to the defaults.\n\n");
    out.push_str("| Context | Key | Action |\n|---------|-----|--------|\n");

    for kb in child_binds {
        let key = label_str(kb.label);
        out.push_str(&format!(
            "| {} | {key} | {} |\n",
            kb.context.label(),
            kb.description
        ));
    }
}

fn write_inheritance(out: &mut String) {
    let children: Vec<_> = all_contexts()
        .filter(|ctx| ctx.parent().is_some())
        .collect();

    if children.is_empty() {
        return;
    }

    out.push_str("\n## Context Inheritance\n\n");
    out.push_str("Child contexts inherit their parent's bindings and add their own.\n\n");

    let mut by_parent: Vec<(KeybindContext, Vec<&str>)> = Vec::new();
    for child in &children {
        let parent = child.parent().unwrap();
        if let Some(entry) = by_parent.iter_mut().find(|(p, _)| *p == parent) {
            entry.1.push(child.label());
        } else {
            by_parent.push((parent, vec![child.label()]));
        }
    }

    for (parent, kids) in &by_parent {
        let list = kids.join(", ");
        out.push_str(&format!(
            "- **{}** is the base for: {list}\n",
            parent.label()
        ));
    }
}

pub fn generate() -> String {
    let mut out = page_header("Keybindings", "Defaults, precedence, rebinding from Lua.");
    write_leader(&mut out);
    write_focus(&mut out);

    for &ctx in MAIN_CONTEXTS {
        write_section(&mut out, ctx);
    }

    write_context_specific(&mut out);
    write_inheritance(&mut out);
    write_overrides(&mut out);

    out
}

fn write_overrides(out: &mut String) {
    out.push_str("\n## Overriding Keybindings\n\n");
    out.push_str(
        r#"[Experimental Lua plugins](/docs/configuration/#experimental-features) and `init.lua` can override single keys at runtime.

Caudra applies bindings in this order:

1. Open modals, pickers, and overlays handle their own keys first, including help, plan forms, and permission prompts.
2. The last `caudra.keymap.set` wins. Duplicate bindings produce a warning.
3. Built-in defaults from the tables above. `caudra.keymap.del` removes an override so the default returns.

Multi-key chords and actions such as `Type` to filter cannot be remapped. `/help` and the splash screen show defaults even when pressing a key runs an override.

"#,
    );
    out.push_str("### Recovering from a bad keymap\n\n");
    out.push_str(
        "If a remapped `Ctrl+C`, a stuck modal, or a plugin error blocks input, start without Lua:\n\n",
    );
    out.push_str("```bash\ncaudra --no-plugins\n```\n\n");
    out.push_str(
        "This run skips all plugins and both `init.lua` files even with `lua_plugins` enabled. \
         Built-in tools and keys, `caudra.toml`, `permissions.toml`, custom commands, and environment files still work.\n\n",
    );
    out.push_str("## Shell and images\n\n");
    out.push_str(
        r#"Shell prefixes and paste actions have fixed bindings.

- `!` runs a command with a 5-minute timeout. `!!` also hides the command and output from the agent.
- `Ctrl+V` pastes a clipboard image into the prompt for vision models. Image paths also work.
- Pastes of at least 3 lines or over 150 characters fold into tokens. Click a token or focus it and press `Enter` to edit the full text.
"#,
    );
}
