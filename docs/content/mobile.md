---
title: "Caudra Mobile"
description: "Follow and steer sessions from your phone, and get a notification when a session needs you."
---

Caudra Mobile signs in to a running [`caudra serve`](/docs/serve/) like a browser. Use it to follow sessions, answer questions and permission requests, and open files, changes, and terminals.

## Install and upgrade on Android

The Android APK is shared with testers and is not yet in an app store. The iOS app comes later.

- To install, open the APK on your phone.
- To upgrade, open the new APK in the system installer, or run `adb install -r caudra-dev-arm64.apk` from your computer.

Install an upgrade over the app, from an APK signed with the same key, and do not uninstall first. The app then keeps your pairing, follows, and waiting messages.

## Pair a server

Pairing signs the app in to `caudra serve` on the computer that runs your sessions.

1. On that computer, run setup for the way the phone reaches it:

   | Command | Address | Use it |
   | --- | --- | --- |
   | `caudra mobile setup`, then choose [Caudra Connect](/docs/connect/) | A private HTTPS address | Away from home |
   | `caudra mobile setup --lan IP`, with the computer's LAN address for `IP` | The LAN address, over plain HTTP | On a trusted network. Join the same network on your phone |

2. Answer whether to start the server at login. Restarting stops sessions running inside the server. [Session hosts](/docs/serve/#session-hosts) keep running.
3. When the QR code appears, tap `Scan QR code` in the app.

For a fresh code, run `caudra serve pair` or enter `/pair-phone` in the TUI. If the camera is unavailable, paste the sign-in link into `Pair a server` and tap `Sign in`. A link signs in one device, once, within 5 minutes, as [Another device](/docs/serve/sign-in/#another-device) describes.

The app keeps its sign-in in the phone's encrypted storage. [Devices](/docs/serve/sign-in/#devices) lists it as `Caudra app on Android`.

| To | Do |
| --- | --- |
| Sign the phone out and forget the server | In `Settings`, tap the server, then `Sign out` |
| Sign the phone out from another device | Sign it out in [Devices](/docs/serve/sign-in/#devices). The app then asks for a new link |
| Switch between paired servers | Tap the server's name at the top of the home screen |
| Pair another server | Tap `Add server` in the same list |
| Give a server a name only this phone uses | In `Settings`, tap the server, then `Rename…` |
| Go back to the server's own name | Choose `Use the server's name` in the same sheet |

By default, the app uses the server's own name. This is its host name until someone renames it for all devices in [Nodes](/docs/serve/nodes/) or `Linked machines`.

### Pair a server the app already has

The app keeps one entry per server, whichever address you paired it at.

- When you pair a server the app already has, for example first over Tailscale and then at its connect address, the app keeps the new sign-in. It adds the old entry's addresses, waiting messages, and drafts to it.
- The app then signs the old device out of the server, so notifications arrive once. When the server cannot confirm that sign-out, the app says so, and you can sign the old device out in [Devices](/docs/serve/sign-in/#devices).
- The app matches a server too old to send its ID at sign-in only by host name.
- When two entries you paired earlier reach one server, `Settings` says so. `Merge` keeps the entry that reached the server last, with the other's addresses, waiting messages, and drafts.
- A merge preserves the name you gave the retained entry. If you did not name it, the app uses the other entry's custom name.

## Addresses

After sign-in, the app learns the [server addresses](/docs/mobile/addresses/) and shows which route it uses.

## Use the app

Use `Home` to check the selected server, `Workspace` to find a session, and `Apps` to open [Caudra Apps](/docs/apps/). Tap a session to open its chat.

### Home screen

`Home` puts sessions that need a response first. Below them, you can reopen terminals, check running work and recent finishes, or pick up a chat under `Resume`. Each session section shows up to three rows. Tap `Show all` to open the full list in `Workspace`.

### Find sessions in Workspace

In a chat or terminal, start anywhere along an edge. Change direction without lifting your finger. Release when the destination appears.

| Start | Swipe | Opens |
| --- | --- | --- |
| Left edge | Up then right | `Sessions` |
| Left edge | Down then right | `Projects` |
| Right edge | Up then left | `Terminals` |

You can also tap the chat title to open the switcher. It has a `Terminals` button above the tabs.

`Projects` lists projects and worktrees by machine. Search by machine, project, branch, or path. Tap a project or worktree to see its sessions, then tap `New session here` to start one there. Choose `All projects` to remove the selection.

`Sessions` lets you search across projects and filter by status. When you open `Sessions` directly, it starts on `Needs you` if a session waits for you, otherwise on `All`. Tap the active filter again to return to `All`.

| Filter | Sessions |
| --- | --- |
| `Needs you` | Waiting for an answer, approval, or secret |
| `All` | Every session |
| `Working` | Running a turn |
| `Finished since you looked` | Changed since a signed-in device last opened them |

Each row shows:

- For a waiting session, what it waits for and how long it has waited. Other rows show the first line of the latest reply, then the project, branch, and machine.
- For a session that works or waits for you, its plan as a line of dots around the current step, as many as the row holds: green for done, amber for in progress. Stacked dots at either end stand for the steps that do not fit. Tap the line to list every step.
- For a working session, a spinner. It is violet while the agent builds, and pink in Plan mode, where the status reads `Planning`.
- For a finished session, a button that opens its [turn receipt](#review-a-turn).

| To | Do |
| --- | --- |
| Find words in titles and transcripts | `Search` |
| Group rows by project or machine | Tap `Group` |
| Archive or pin a session | Swipe left to archive or right to pin. Tap `Undo` to reverse either action |
| Reconnect | Pull down the list |

Reconnecting checks nearby addresses first, reopens connections, and reloads the lists. A banner warns while live status may be out of date.

When the phone stops the app, or you swipe it away, the app opens again on the chat or terminal it showed last, with `Home` behind it. A link or a share opens its own page instead.

### Check Apps on the phone

`Apps` lists the selected server's apps, with those that need attention first. On Android, tap an app to use its interface. Apps without an interface open their tools. On iOS, every app opens its tools.

Tap the gear beside an app to check recent runs, inspect tools and connections, or pause and resume triggers.

To run a tool on the phone, open it under `Tools`. Enter JSON input, or leave `{}` for a tool that takes no input. Tap `Review call`, check the input, then tap `Run tool`. If the server asks for confirmation, review the connections and permissions before you choose `Allow once` or `Decline`.

### Start a session

`New session` starts a session on the paired server.

1. Write a prompt or leave it empty for a blank chat. `Return` adds a line.
2. Check the machine, project, checkout, and model. A worktree that a session added appears under its original checkout with the session's name and status.
3. For a separate Git branch, turn on `New worktree`. Caudra generates a branch name and starts at the selected checkout's last commit. You can change the name or base. Uncommitted changes stay in the original checkout.
4. Tap `Start and send` to send your prompt or `Open chat` to start without sending. [Shared content and prompt links](#share-to-caudra) open as drafts.

Caudra creates the worktree only when you start. If the session fails to start after that, retry in the new worktree.

Choose [Incognito](/docs/sessions/#incognito-sessions) for a read-only chat that stays on this device only while the app runs. Going back keeps the chat open. Discard it to clear the conversation and draft.

### Chat

A chat streams replies, reasoning, and tool calls as they run.

- Consecutive notices about the environment, mode or memory fold into a count. Tap the count to list the notices, then tap a title to read its details.
- A clock above the message box shows the elapsed time. When the turn ends, its footer shows how long the turn took, and `Copy response` there copies the turn's replies.
- [Permission requests](#approve-a-call) and questions open as sheets. After you answer a session, the chat offers the next one that waits.
- If a server restart cuts off a turn, a notice says whether its tasks restarted and what your next prompt does.

| Control | What it does |
| --- | --- |
| `Stop` | Ends a running turn |
| `Next` | Sends a follow-up after the turn ends |
| `Guide` | Adds a follow-up before the next model request |
| `Retry now` | Skips the wait before an automatic retry |
| `Jump to latest` | Resumes following new output after you scroll up |
| `Find in conversation` in the header | Steps through matches |
| `Conversation turns` | Jumps to a prompt |
| Pinned bar | Returns to the expanded row's header after you scroll past it. `Collapse` closes the row |

A long session opens on its latest messages. Scroll to the top to load earlier ones, including those from before a compaction, below a `Context compacted` divider.

### Check Git history from chat

For a session in a Git worktree, tap `Git Graph` in the chat header to inspect the checkout's history. Press Back to return to the chat with your draft still in the composer.

### Tool output

Tap a tool call to read its output in chat, in a subagent conversation, or in a side answer. Tap its line again to close it.

- Expand a `batch` or `code` call, then tap a call inside it to inspect that result.
- As you scroll through nested calls, their headers stay at the top. Tap a pinned header to return to the call or its up arrow to collapse it.
- Edits show a diff for each file.
- Shell calls show the command and separate standard output from errors.
- Markdown keeps its formatting, and todo lists show each item's status.
- For a large event, `Load details` fetches its output.
- Tap a decision chip to open `Decisions` with the outcome and timing, including for a call inside a batch.

`Open output` opens a command's output in a sheet that updates while the command runs. It is on a shell call, in the call's action sheet, and on a command in `Tasks`. The sheet's header shows the command's status, an icon for whether it runs in the background, and its elapsed time.

| Control in the output sheet | What it does |
| --- | --- |
| `Show in chat` | Scrolls to the call, opening the subagent's conversation first when a subagent ran it |
| `⋮` | Copies the command or its output, and opens a background command in `Tasks` |
| `Move to background` and `Stop command` | In the `⋮` menu while the command holds up its turn, on a server that offers them. `Stop command` asks first |

### Read replies

Replies show images, links, code, and cards that you can tap.

- Tap a local image to see it full screen.
- File links open in the editor, and numbered footnotes open in a sheet.
- `Copy code` copies a code block.
- Code blocks and the commands in tool cards are coloured by language. The body of a heredoc, such as the lines after `python3 - <<'PY'`, takes the colours of the program that reads it.
- A shell card shows its command one statement to a line, and breaks long `&&` chains and pipelines after each operator. A `code` card lays out its snippet the way Prettier lays out TypeScript. `Copy code` copies the text as written.
- A `Review` card pairs each quoted passage with its comment.
- Tap a document card to open it. For example, a PDF opens in the phone's viewer.

### Prompt queue

A line above the message box counts the waiting prompts, such as `2 queued`. Tap it to show them. A prompt's menu moves it up or down, switches it between `Guide` and `Up next`, or deletes it.

| Action | What it does |
| --- | --- |
| `Edit` | Opens the prompt in the message box. `Save` keeps its place |
| `Send now` | Releases a prompt from `Held until sent` |
| `Replace current run` | Interrupts the turn to run the selected prompt |

### Row and prompt actions

Touch and hold a chat row to open its action sheet. A short swipe left reveals `More`, which opens the same sheet. With a screen reader on, `More` appears below the row.

Choose `Review passages` in the main chat to comment on a prompt, reply, reasoning, tool input or loaded output. Tap a line. To include more lines, choose `Extend selection` and tap the other end. Tap `Add note`, write your comment and tap `Save`.

You can collect notes from several rows. Tap the pending note count above the message box to edit them. `Send to composer` adds the quotes and comments to your draft without sending it.

| Row | Actions |
| --- | --- |
| A reply | `Copy`, `Copy as Markdown`, and `Cite in composer`, which quotes the reply in your draft |
| A prompt | `Cite in composer`, and the prompt actions below |
| A row in a subagent conversation | Copy and open actions only |
| A row in a side answer | Copy actions and `Cite in composer` |

A prompt's sheet lists only the actions the session supports:

| Prompt action | What it does |
| --- | --- |
| `Retry` | Runs the prompt again |
| `Fork before this prompt` | Starts a separate session from that point |
| `Edit` | Removes the prompt and everything after it. The prompt replaces your draft |
| `Revert…` | Asks whether to restore the conversation, the files, or both |
| `Undo the last revert` | Reverses the revert until another prompt starts |

### Finished plans

When a turn in `Plan` ends with a plan, a `Plan complete` card appears above the message box. Tap the title to hide or show the choices.

| Choice | What it does |
| --- | --- |
| `Implement plan` | Switches the session to `Build` and runs the plan |
| `Clear context and implement` | Asks first, then starts the plan in a new session |
| `Refine plan` | Hides the card, so you keep working on the plan in the message box |
| `Ask about the plan` | Opens a side question and leaves the plan waiting |

### Side questions

A side question asks about the conversation without adding to it. The main turn continues.

- Tap `Side question` beside usage, or send `/btw` and a question.
- For a summary, tap `Catch me up` in `Controls`, or send `/catchup` with an optional topic.
- The `Side question` sheet shows the thread as one chat. Each question is a prompt, followed by its answer and the read-only tools it runs. Its title and follow-up box stay in view as you scroll.
- `Stop` ends a running answer. `New thread` starts again without the earlier questions. `Forget` also closes the sheet.

On servers that support [side question summaries](/docs/serve/chat/#summaries-from-side-questions), the next step depends on where you opened the thread:

| Opened from | How to use the answer |
| --- | --- |
| Chat | Choose `Summarize for chat`, then `Use in chat` to add the summary to your draft. |
| `Ask about this` on a question | Choose `Suggest an answer`, then `Apply to form`. Check or edit the answers before submitting. |
| `Ask about the plan` | Choose `Refine plan`, then `Use` to add revision instructions to your draft. The plan stays in Plan mode. |

### Chat controls

The chat's header holds `Find in conversation` and `Controls`, plus `Follow` when [live progress](/docs/mobile/push/#live-progress-on-android) is on.

| In `Controls` | What it does |
| --- | --- |
| `Catch me up` | Asks a [side question](#side-questions) for a summary |
| `Changes` | Opens the files each turn changed, as diffs. A file here or in a tool card opens in an editor |
| `Turn receipt` | Opens the [turn receipt](#review-a-turn) |
| `Terminal` | Opens a [terminal](#terminals) in the session's directory |
| `Rename session` | Renames the session |
| `Keep screen on` | Keeps the display on while a chat is open and the app is in the foreground |
| `Notifications` | [Silences the session's notifications](/docs/mobile/push/#snooze-mute-and-quiet-hours) |
| `Full screen` | Hides the header and the system bars |
| `Undo the last revert` | Reverses the last revert |

`Controls` also opens the session's todo list, its [background work](#background-work-and-subagents), and its latest prompts.

In full screen, the chat reaches the top edge of the screen.

- On Android, swipe in from an edge to show the bars for a moment.
- `Back` leaves full screen for this chat only, so the next chat still opens in full screen.
- `Exit full screen` in the top corner turns it off for later chats too. The button beside it keeps the screen on.
- `Chats` in `Settings` sets full screen and keep screen on for every chat. `Terminal` does the same for [terminals](#terminals).

### Background work and subagents

The `Tasks` sheet, which `Controls` opens, lists the session's background work.

| Section | Lists |
| --- | --- |
| `Tasks` | The session's subagents and shells, each with its latest report and a button that stops it while it runs |
| `Hooks` | [Hooks](/docs/hooks/) with their state, such as `Needs approval`, and the reason |
| `Remote commissions` | With [agent messaging](/docs/messaging/) on, the commissions the session's agent requested, with `Watch` on each one a machine has started |

In `Hooks`, arm or disarm a hook, or pause and resume them all.

A running subagent's `Activity` tab shows up to ten recent steps. When the subagent finishes, the card switches to `Results` unless you are reading `Brief` or `Details`. Tap `Guide` to write a follow-up to a running subagent. A background shell's card offers `Open in Tasks`.

Tap `Full transcript`, or a subagent's row in `Tasks`, to open the subagent's conversation. Its header holds:

- Above the subagent's name, `Main`, which returns to the session, and the name of each subagent that started this one, which opens that conversation.
- Below the name, the subagent's status, model, tool calls, and elapsed time.
- `Show in chat`, which scrolls the conversation that started the subagent to its call.
- `Processing prompt`, which shows how much of the prompt the model has read.
- The todo count, which shows the subagent's own list.
- `Subagent actions`, with `Move to background`, `Retry now`, `Model`, and `Stop subagent`, which asks first. When offered, `Move to background` lets the main turn continue without waiting for the subagent.

Use the message box at the bottom to guide the subagent. The conversation shows when it takes your guidance, and each turn ends with a footer as in the main chat.

- `Send guidance` queues your message.
- `Replace…` under `More ways to send` asks first, then stops the turn and starts another with your message.
- When the subagent cannot take guidance, for example after it finishes, a line below the box explains why.

While subagents or shells run, a chip beside the activity line above the message box counts them, such as `2 running`, with badges such as `1 waiting` and `1 failed`. With only armed hooks, it reads `Activity`. Tap it for the `Activity` sheet:

| Section | Tapping a row opens |
| --- | --- |
| `Running subagents` | The subagent's conversation |
| `Shells` | The shell's output |
| `Subagents waiting for you` | The subagent's conversation |
| `Hooks` | `Tasks` at its `Hooks` section |

Rows show each subagent's and shell's status and elapsed time, with a stack of layers for work in the background and an hourglass for work the turn waits for.

### Composer and session controls

The message box takes your prompt, attachments, and mentions. Type `/` for commands or `@` to mention a file or session.

- `Attach` offers `Camera`, `Photos`, and `File`.
- Each attachment shows above the message box with an estimate of the tokens it adds, and its `×` removes it.
- Tap a quote or text attachment to read and edit it before you send. Tap a file mention to see its path, or a PDF to see its size.

The row above the message box shows the mode (`Plan` or `Build`), model, effort, and [permission mode](/docs/permissions/). Tap a setting to choose a value for the next prompt. While a turn runs, the model and effort sheet stays open after a choice. Where supported, `Switch now` applies it to the running turn's next request.

- `Goal` shows the session's goal and status and lets you set, replace, or clear the goal.
- `Autopilot` turns autopilot on or off.
- Scroll sideways for more controls. [Usage](#usage) stays visible on the right. Held or closed chats show only usage.

### Devices and archived sessions

Search `Settings` by name or tap a group under `This phone` to change notifications, terminal controls or chat preferences. Tap a server to see its addresses and notification status.

`This server` also opens [`Usage`](#usage), [`Terminals`](#terminals), `Archived sessions`, and `Devices` for the server on the home screen.

- `Devices` shows how each signed-in device reaches the server, as in the [web UI](/docs/serve/sign-in/#devices). In another device's `⋮` menu, `Details` shows sign-in, last use, and expiry times. `Sign out` asks for confirmation. That device then needs a new link.
- `Linked machines` below `Devices` marks the server as `Hub` and counts linked processes on its machine. It lists paired [nodes](/docs/serve/nodes/), their online status, and how each process connects. The rename button on a server or machine changes its name for every device.
- `Archived sessions` lists the server's archived sessions. Tap `Unarchive` on a row or choose `Delete` in its `⋮` menu. Deletion requires confirmation and cannot be undone.

### Approve a call

A permission request opens a sheet that names the asking agent and asks about the call the way the terminal prompt does, such as `Allow shell command?`. A tool Caudra does not ship keeps its name in the title.

| Request | What you see |
| --- | --- |
| Shell command | The full command and working directory |
| File edit | A diff and a note if the final line break changed |
| File write | The entire file, marked `Whole file` |
| Other tool input | `Other input`, followed by any server notes on the call |
| Target | A separate block, such as `Run command` with its working directory |
| `Scopes` | Commands and working directories for scopes missing from the targets |

- If all commands share a working directory, it appears once below the command. The sheet skips a target that only repeats the exact command.
- Blocks keep line breaks. Multiline commands, targets, and diffs show their line count.
- A block too long to show ends with a note such as `And 12 more lines.`
- The buttons stay in view. If the request does not fit on screen, scroll to the end before choosing `Allow once`.

The sheet offers to allow the call only when it shows the whole request in a form you can read. It shows `Review on the computer to allow this call.` instead for a request with any of these:

- A command or target longer than 60 lines
- More than 3 blank lines in a row
- A character that does not show
- A number the phone cannot hold exactly

To remember a decision, choose its lifetime and confirm. When the phone cannot show the scope, deny the call or review it on the computer. Answers do not wait in the offline queue.

### Review a turn

`Turn receipt` shows how a turn ended and which files it changed. Open it from `Controls` in the chat or from the button on a finished session row.

- Pull the receipt down, or tap `Refresh` in its header, to read it again. Section headings stay in view as you scroll.
- Failed and cancelled turns label the last message `Partial output`.
- `Checkout at review` names the branch and commit the phone read when you opened the receipt.
- Expand an uncommitted file to read its current diff, even without a code host. A drawing or a workbook shows its change summary instead of hunks. Tap the summary to add a question about those changes to the session's draft. If the branch or commit changed, refresh the receipt first.

A linked pull request shows its review decision and checks.

| Check state | Means |
| --- | --- |
| `Not run` | The host reported no checks |
| `Unknown` | The phone could not verify a result |
| `Stale` | The checks do not cover the checkout shown, for example because it has uncommitted edits |

Tap a failed check or a diff hunk to add a fix request to the session's draft. Edit it in chat before sending.

### Hand work to Caudra

`Project queue` lists the open cards on the project's [board](/docs/board/). When a connected [code host](/docs/integrations/) serves the project's repository, it also lists the open issues assigned to you there.

1. In `New session`, choose a project, then tap `Project queue`.
2. On a card, tap `Start session` or `Start in new worktree`. On an issue, tap `Hand to Caudra`.
3. Review the checkout and message in `New session`.

| Source | Action |
| --- | --- |
| Board card | Edit the [card prompt](/docs/board/#start-a-session-from-a-card), then tap `Start and send`. The app links the saved session to the card. |
| Issue | Tap `Open chat` to put the title, link, and body in the composer. Edit the draft there before sending. |

A card's session stays on its machine and in its project. If the checkout disappears, the app tells you why it cannot start the session. If the card or issue changes, review the update and confirm again. The app keeps your edits to the card prompt.

### Move a session from the computer

A session that a TUI on the computer holds open takes no prompts on the phone. Above the composer, a note names the holder and its process, such as `Open in a TUI (pid 1234)`. On Linux and macOS, the note offers two moves to the server:

- `Move to server` asks the TUI to let go once its current turn ends. The app shows the wait.
- `Move to server now` asks you first, then has the TUI stop the turn and the subagents it started.

The TUI saves the session and closes its tab, and the chat opens on the phone with everything the TUI saved.

- When the TUI keeps the session, for example because its workbench has unsaved edits, the note shows the reason and the session stays in the TUI.
- When the server cannot ask the holder, as on Windows or with an older Caudra, the note says so and offers no move. Close the session there, then tap `Open here`.
- Sessions of a TUI [linked](/docs/serve/link-tui/) to the server need no move. The phone opens them through the TUI and steers them there.
- A session that the server closed to remove its worktree shows `Reopen`, which opens it from where the server moved it.

[Move a session to the server](/docs/serve/composer/#take-over-a-session) describes the move in full.

### Terminals

The app opens shells on the server and its linked machines. The shell keeps running when you leave the terminal or put the app in the background. When you come back, the app replays the screen but does not repeat clipboard writes, bells, or notifications.

- In `Settings`, open `Terminals`. If you have linked machines, choose one under `Machine`. Each row shows the shell's directory, running state, and any progress the program reports.
- Tap a row to open it, or choose `End` in its `⋮` menu to remove it. If the shell is running, confirm removal.
- On the home screen, `Terminals` lists running shells above the sessions by title, directory, and machine if you have linked machines. Tap a row to open it or `All terminals` for the full list.

| Start a shell from | Action | Directory |
| --- | --- | --- |
| `Terminals` | Tap `New shell` | Choose a project or worktree directory |
| Home screen | Tap the terminal button at the top. Choose a machine if you have linked machines | Choose a directory |
| An open terminal | Tap the title, then `New terminal` | The current directory on the same machine |

The header shows the program's title or, if unset, its directory. Tap the title to switch terminals or choose `All terminals` to return to the list. `End` stops the shell. When a login shell exits, as after `exit`, the terminal closes and the app goes back. A progress bar appears at the top when the program reports progress.

- `Keep screen on` keeps the display on while the terminal is open in the foreground.
- `Full screen` hides the header and system bars. Use the top corner buttons to switch terminals, keep the screen on, or exit full screen. `Back` leaves full screen for this terminal only. `Exit full screen` turns it off for future terminals too.
- Pinch to resize text. Swipe sideways to scroll if the program reads the mouse wheel. In full-screen programs without mouse input, this sends `Left` or `Right`.
- Programs can read the phone's light or dark theme and follow changes.
- While the terminal is visible, bells and program notifications appear as short notices.

### Terminal keys and typing

The terminal adds two rows of keys below the screen.

Below the screen, two rows of keys add what a phone keyboard lacks: `Esc`, `/`, `-`, `Home`, `End`, `Tab`, `Ctrl`, `Alt`, the arrows, `PgUp`, and `PgDn`.

- Swipe up on a key with a small second label for that key instead: `~` on `Esc`, `\` on `/`, `|` on `-`, `Shift+Tab` on `Tab`, and the previous or next shell prompt on `PgUp` and `PgDn`.
- `Ctrl` and `Alt` apply to the next key you type. Touch and hold one, or `Fn` while volume up shows it, to lock it until you tap it again.
- Hold an arrow or a page key to repeat it.

| Button beside the keys | Action |
| --- | --- |
| Clipboard | Types the phone's clipboard into the shell |
| `Enter` | Sends `Enter`, or `Alt+Enter` after `Alt`, without raising the keyboard |
| Keyboard | Shows or hides the keyboard. Tapping the terminal or a key leaves it down |
| Pencil | Opens `Compose` for autocorrect or voice typing |

On Android, the keyboard offers no word suggestions in the terminal itself. In `Compose`, `Insert` types the text into the terminal and `Send` also presses `Enter`. Several lines go in as one paste. Each terminal keeps unsent text across app restarts.

### Terminal selection and clipboard

Touch and hold a word in the terminal, then drag the handles to change the selection. If a program such as Caudra's TUI takes mouse input, touch and hold, then drag to select in that program instead. The program copies through OSC 52.

The selection bar offers `Copy`, `Paste`, and `Select all`. For a web link, `Open` asks before opening the browser. For a path, `Open file` opens the file in the app.

Programs such as tmux and Neovim use the clipboard through OSC 52. Under `Terminal` in `Settings`, choose `Ask`, `Always`, or `Never` for each server:

| Setting | Starts at |
| --- | --- |
| `Programs may copy to the clipboard` | `Ask` |
| `Programs may read the clipboard` | `Never`, because the clipboard may hold a password |

- When the app asks, `Always allow` changes the setting to `Always`.
- After `Do not allow`, the app stops asking for that terminal until the app quits.
- A program that may not read the clipboard gets it empty, so it never waits for an answer.

In `Settings`, `Terminal` has these switches on Android:

| Switch | Default | Effect |
| --- | --- | --- |
| `Volume keys as Ctrl and Fn` | Off | Volume down holds `Ctrl` and volume up holds `Fn` for the next key |
| `Back sends Escape` | Off | `Back` sends `Escape` without leaving the terminal or full screen. The back arrow and `Exit full screen` still work |
| `Haptic feedback` | On | Vibrates briefly for each key below the terminal and for bells when Android touch feedback is on |

With `Fn`, use `W`, `A`, `S`, and `D` for arrows, `P` and `N` for page up and down, `T` for `Tab`, `E` for `Escape`, and the digits for `F1` through `F10`.

### Usage

`Usage` in `Settings` shows each provider account's quota windows, reset times, and the age of its last reading. `Refresh` in the header, or pulling the screen down, asks the server for new readings. Linked nodes do not report quotas here.

In a chat, the usage button above the message box shows how full the session's context is. On the paired server, it also shows the lowest remaining quota among the model provider's accounts when a reading is available. Tap it to open `Usage` with the session's totals.

### Inbox

`Inbox` at the top of the home screen lists what waits at the hub, grouped as in the [web UI's inbox](/docs/messaging/web/#the-inbox-in-the-web-ui). It updates when the inbox changes.

| Item | Actions |
| --- | --- |
| A commission that waits for approval | `Review` opens `Commission details`, where you approve it or reject it with a reason |
| A commission that failed | `Dismiss` removes it |
| A held message | `Review` shows its text, then `Release` or `Reject` it |
| Paused group work | `Retry` or `Cancel` |

`Show every commission` lists the hub's commissions, and `Show more` loads more of them. The `⋮` button on a commission opens `Commission details`. There, a commission that is accepted or in progress takes guidance, with `Interrupt its current step` to stop the assignee's current step, and `Cancel` asks for a reason.

`Watch` opens a read-only view of the assignee's live work once a machine starts the commission. Closing the view leaves the work running. See [Commissions](/docs/serve/composer/#commissions) for the web UI.

- `Show whole conversation` adds the rest of the session. `Show only this commission` returns to the commission.
- `Commission details` shows the commission and its actions.

### Share to Caudra

On Android, choose `Caudra` in another app's share menu, then choose `New session` or a chat in `Send to`. The shared text and supported files go into the draft for you to review before sending.

- The chats show in the groups of the web UI's [session picker](/docs/serve/composer/#add-to-a-session). The chat you shared to last on that server comes first under `Suggested`.
- Type in `Search sessions` to find older and archived chats too.

Links open the app with a draft, and never send it.

| Link | Opens |
| --- | --- |
| `caudra://new?prompt=Review%20the%20tests` | `New session`, with a draft for the chat you start |
| `caudra://n/<node>/s/<session>?server=<server-id>` | An existing chat on a particular paired server. Add `&prompt=<encoded-text>` to fill its composer |

Touch and hold the Caudra launcher icon for `New session` and up to three recent chats on the selected server.

### Offline sending and saved chats

A message you send while disconnected waits above the composer, and goes out when the chat reconnects.

- `Edit` puts a waiting message back in the composer, and `Cancel` removes it.
- Waiting messages go out in order. A retry does not start a second turn.
- On an older server, a message that may have gone out before the connection dropped waits for you to `Resend` or `Cancel` it.

Until the server answers, the app shows a dated copy of the session list and up to five recent chats. The outbox and saved chats are private to the app and separate for each server, and Android backup excludes them. Forgetting a server erases them, including messages still waiting to go out. The app also erases them when the server signs the phone out.

### Export diagnostics

`Export diagnostics` in `Settings` builds a short report and opens the share sheet, where you choose the app that receives it. The app never uploads the report itself.

| Topic | Included |
| --- | --- |
| Phone | App version, build, variant, and Android or iOS version |
| Each server | Version, features, connection state, and last check result by address kind (direct, Tailscale, or `caudra connect`) |
| Push service | Kind, registration status, last error, and when the server last accepted a test notification |
| Notifications | Permission and live card count |
| Outbox | Waiting message count |

The report calls servers `server 1`, `server 2`, and so on in `Paired servers` order. It excludes prompts, session titles and IDs, tokens, pairing keys, addresses, host and node names, file paths, and provider account names.

## Push notifications

The server can send the phone a notification when a session needs you, and show live progress on Android. See [Push notifications](/docs/mobile/push/).
