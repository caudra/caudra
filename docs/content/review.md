---
title: "Review"
description: "Mark passages of a reply and send notes on them back."
---

Use Review to mark the exact lines you want changed and send your notes as one prompt.

Approving tool calls before they run is separate from Review. See [Permissions](/docs/permissions/).

## Review notes from mark to send

Review keeps notes pending until you discard them or move them to the composer. Only sending the prompt shares them with the model.

```mermaid
stateDiagram-v2
  state "Pending" as pending
  state "In the composer" as composer
  state "Sent" as sent
  state "Dropped" as dropped
  [*] --> pending : save a note
  pending --> pending : add notes on other messages
  pending --> composer : send to composer
  composer --> sent : send the prompt
  composer --> [*] : delete the paste
  pending --> dropped : discard notes or close the session
  sent --> [*]
  dropped --> [*]
```

## In the web UI

Choose `Review passages` from a row's `⋮` menu to annotate prompts, replies, thinking, or tool rows, including those in child conversations.

- The panel shows Markdown source lines.
- Choose `Tool call` or `Tool result` on tool rows. Only the output already loaded in the row is available for review.

| Action | How |
| --- | --- |
| Select lines | Drag, hold `Shift` and click, or press `Shift` with an arrow key. On a phone, tap the first line, turn on `Extend selection`, and tap the last line. |
| Select all lines | `Ctrl+A` |
| Write a note | `Add note` or `Enter` |
| Save the note | `Save` or `Ctrl+Enter` |
| Cancel the edit | `Escape` |
| Close the panel and keep your notes | `Escape`, outside the editor |
| Edit or delete a note | Click its note marker |
| Edit the first note on a marked line | `E`, with the cursor on that line |
| Add the notes to the composer as one collapsed paste, without sending | `Send to composer` or `Ctrl+S` in the panel |
| Remove pending notes | `Discard notes`, then confirm |

Pending notes in the web UI follow these rules:

- They stay pending across rows, tabs, and panes. The chip above the composer reopens them.
- Notes on a child conversation go to the main session's composer.
- The paste is saved with your draft and survives a page reload.
- Closing the session, signing out, or replacing its conversation through rewind, restore, or reload drops pending notes.

## Opening

In the terminal interface, open Review in one of these ways:

- `Ctrl+X r` opens the last assistant reply.
- `/review` does the same from the command palette.
- Click `⋮` beside a message or right-click it if the terminal forwards the click. Choose `Review passages` to review any message, including thinking blocks, tool results, and your own prompts.

## Marking a passage

In the terminal, the Review modal shows the message with a caret.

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

- To select with the mouse, drag across a passage or double-click a word. Releasing the button copies what you selected.
- A `▌` marks the rows you are about to annotate. A `●` marks rows that already carry a note.
- A note quotes the Markdown that produced those rows instead of the displayed characters, so lists and emphasis survive.

## Writing a note

In the terminal's Review modal, `Enter` opens a note editor below the selected passage.

1. Type the comment.
2. Press `Ctrl+S` to save, or `Esc` to go back without saving. An empty comment does not save.
3. In the passage view, mark another range and repeat.

## Sending

In the terminal's Review passage view, `Ctrl+S` puts all notes in the composer as one collapsed paste. Add context and press `Enter` to send, or delete the paste to start over.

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

- The `surface` attribute appears only when the passage came from somewhere other than assistant text.
- Once sent, the transcript draws the block as a review card instead of raw tags. Selecting and copying that card gives you the block above, the same way copying rendered Markdown gives you its source.

## Notes across messages

In the terminal, `Esc` closes Review without discarding pending notes. Open another message to add more. Caudra shows how many are waiting.

Starting a new session or loading another one drops pending notes.
