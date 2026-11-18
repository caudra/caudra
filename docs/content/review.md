---
title: "Review"
description: "Mark passages of a reply and send notes on them back."
---

Use Review to mark passages of a reply and attach notes to them, then send every note back as one prompt. Use it when part of an answer is wrong and the rest is fine, so you can point at the exact lines instead of describing them.

Approving tool calls before they run is separate from Review. See [Permissions](/docs/permissions/).

## In the web UI

Choose **Review passages** from a row's `⋮` menu. It works on prompts, replies, thinking, and tool rows, including child conversations. The panel shows markdown source lines. Tool rows have separate **Tool call** and **Tool result** choices. Tool results include only the output already loaded in the row.

Drag or Shift-click to select lines, or use the arrow keys with Shift. `Ctrl+A` selects all lines. On a phone, tap the first line, turn on **Extend selection**, and tap the last line. Choose **Add note** or press Enter, then save with **Save** or `Ctrl+Enter`. Escape cancels the edit. Outside the editor, Escape closes the panel and keeps your notes. A note marker opens its note for editing or deletion. With the cursor on a marked line, `E` edits its first note.

Notes stay pending across rows, tabs, and panes. The chip above the composer reopens them. **Send to composer**, or `Ctrl+S` in the panel, adds the notes as one collapsed paste without sending. The paste is saved with your draft and survives a page reload. **Discard notes** removes pending notes. Child-conversation notes go to the main session's composer. Closing the session, signing out, or replacing its conversation through rewind, restore, or reload drops pending notes.

The sections below describe the terminal interface.

## Opening

You can open Review in three ways:

- `Ctrl+X r` opens the last assistant reply.
- `/review` does the same from the command palette.
- Click `⋮` beside any message, then pick **Review passages**. Right-clicking the message is an optional shortcut when the terminal forwards it. This reaches thinking blocks, tool results, and your own earlier messages.

## Marking a passage

The modal shows the message with a caret.

| Key | Action |
|-----|--------|
| `↑` `↓` | Move the caret one row |
| `←` `→` | Move the caret one character, carrying on to the next row |
| `PageUp` `PageDown` | Move half a page |
| `Home` `End` | Start or end of the row |
| `Ctrl+Home` `Ctrl+End` | Start or end of the message |
| `Shift` with any motion | Extend the selection. Moving up or down takes whole rows |
| `Ctrl+A` | Select the whole message |
| `Ctrl+C` | Copy the selection |
| `Enter` | Write a note on the selection, or on the caret's row |
| `n` `p` | Jump to the next or previous note |
| `e` `d` | Edit or delete the note under the caret |
| `Ctrl+S` | Send every note to the prompt |
| `Esc` | Clear the selection, or close |

To select with the mouse, drag across a passage or double-click a word. Releasing the button copies what you selected.

A `▌` marks the rows you are about to annotate. A `●` marks rows that already carry a note.

A note quotes the markdown that produced those rows rather than the displayed characters. This preserves lists and emphasis.

## Writing a note

`Enter` opens an editor with the passage above it. Type the comment and press `Ctrl+S` to save, or `Esc` to go back without saving. An empty comment does not save.

You return to the passage view, where you can mark another range and repeat.

## Sending

`Ctrl+S` combines every note into one block and puts it in the prompt editor as a collapsed paste. Add any extra context, then press Enter to send. Nothing reaches the model until you do, so you can still delete the paste and start over.

The block looks like this:

```
<review>
Address each note on my previous message.

<note>
> HNSW always outperforms IVF-PQ for recall at any scale.
Overstated. Add the memory-budget caveat and cite the benchmark.
</note>

<note surface="tool result">
> {"latency_ms": 1240, "recall@10": 0.91}
Where did this come from? It contradicts the first section.
</note>
</review>
```

The `surface` attribute appears only when the passage came from somewhere other than assistant text.

Once sent, the transcript draws the block as a review card rather than raw tags. Selecting and copying that card gives you the block above, the same way copying rendered markdown gives you its source.

## Notes across messages

Notes remain pending until you send them. Press `Esc` to leave the modal, open a different message, and keep adding notes. Caudra reminds you how many are waiting.

Starting a new session or loading another one drops pending notes, because the messages they point at are gone.
