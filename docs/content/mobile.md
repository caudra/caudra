---
title: "Caudra Mobile"
description: "Follow and steer sessions from your phone, and get a notification when a session needs you."
---

Caudra Mobile signs in to a running [`caudra serve`](/docs/serve/) like a browser. Use it to follow sessions, answer questions and permission requests, and open files, changes, and terminals.

## Install and upgrade on Android

Download `caudra-android-preview.apk` from the GitHub release assets for a preview or release candidate. Stable releases use `caudra-android.apk`. Each APK supports ARM64 and x86_64. A native iOS app is planned.

Preview, stable, and local test builds install as separate apps. Pair each one you use. If a release has no Android changes, it includes the previous APK. Check the Android version on the release page before updating.

- **Switching from the discontinued Expo app:** Install the new app alongside the old one and [pair each server](#pair-a-server) again. Your preferences and session follows stay in the old app. Turn off its notifications to avoid duplicate alerts. Finish any drafts and send any queued messages there before you uninstall it.
- **Updating the native Android app:** Open the new APK on your phone. Install it over the existing app without uninstalling first. Android keeps the app's data when the package and signing key match.

## Pair a server

Your **hub** is the machine running `caudra serve`. Pair your phone with the hub to reach its sessions and [linked nodes](/docs/serve/nodes/).

1. On the hub, run setup for the way the phone reaches it:

   | Command | Address | Use it |
   | --- | --- | --- |
   | `caudra mobile setup`, then choose [Caudra Connect](/docs/connect/) | A private HTTPS address | Away from home |
   | `caudra mobile setup --lan IP`, with the hub's LAN address for `IP` | The LAN address, over plain HTTP | On a trusted network. Join the same network on your phone |

2. Answer whether to start the server at login. Restarting stops sessions running inside the server. [Session hosts](/docs/serve/#session-hosts) keep running.
3. When the QR code appears, tap `Scan QR code` in the app.

For a fresh code, run `caudra serve pair` or enter `/pair-phone` in the TUI. If you cannot use the camera, tap `Paste link`, enter the sign-in link, then tap `Connect`. Each link signs in one device and expires after five minutes. See [Another device](/docs/serve/sign-in/#another-device).

On Android 17 or later, allow local network access when you pair over a LAN. The app keeps its sign-in in encrypted storage.

| To | Do |
| --- | --- |
| Forget a hub on this phone | Tap the hub name, then `Settings` > `Connection` > `Forget this hub`. This also deletes its drafts and queued messages on the phone |
| Revoke a sign-in on the server | Sign the device out in [Devices](/docs/serve/sign-in/#devices) |
| Switch hubs | Tap the hub name at the top of `Home` |
| Give a hub a nickname and color on this phone | Tap the hub name, then `Settings` > `Connection` > `Nickname and color` |
| Lock the app immediately | If app lock is on, tap the hub name, then `Lock now` |
| Pair another hub | Tap `Connect another hub` in the same list |

### Pair a server the app already has

The app keeps one entry per server. Pairing again replaces the sign-in and refreshes the addresses for that server. Revoke any unused sign-ins in [Devices](/docs/serve/sign-in/#devices).

## Addresses

The app learns the [server addresses](/docs/mobile/addresses/) at sign-in. `Settings` > `Connection` shows the last address it used.

## Use the app

Use `Home` to check the selected server, `Workspace` to find a session, and `Apps` to open [Caudra Apps](/docs/apps/). Tap a session to open its chat.

### Home screen

`Home` puts sessions that need a response first. Tap a session to review the request or read the latest reply. Tap a step line to see the task list.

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
| `Needs you` | Waiting for an answer, approval, or secret, or for a [model provider](/docs/serve/chat/#model-provider-problems) that does not answer |
| `All` | Every session |
| `Working` | Running a turn |
| `Finished since you looked` | Changed since a signed-in device last opened them |

For a session that works or waits for you, tap its step line to see the current task and the steps around it. The list tells you when earlier or later steps are missing.

Swipe a session on Home or in `Sessions` to file it. A short, quick swipe is enough. Both changes offer `Undo`.

| Swipe | What it does |
| --- | --- |
| Left | Archives the session. A session that works or waits for you springs back |
| Right | Pins the session, or unpins it |

The menu of a session has the same actions.

When you open the app, it shows the sessions it last knew while a thin bar at the top says that it is updating. The list then follows the hub by itself. To refresh it anyway, pull down at the top of Home, Workspace, Inbox, a file list or Archived sessions, or tap `Refresh sessions`. If the phone is offline, tap `Reconnect`.

### Read and edit project files

In `Workspace` > `Projects`, choose a project or worktree and tap `Files`. Git labels show changes in a worktree. Tap `Refresh` to check again.

Open a text file and tap `Find in file` to highlight matches. Use the arrows to move between them. Line numbers follow the file, even when a long line wraps.

Tap a line number to select that line. To extend the selection, press and hold another line number. You can also select text with Android’s selection handles. Open `More actions` to see which lines you picked.

- `Copy reference` copies a path like `src/main.kt:12-18`.
- `Explain with agent` adds the full lines and their path to a new session draft for that checkout. The excerpt includes unsaved edits.
- `Request changes` lets you describe the edit first. Tap `Review draft` to open the message with the selected lines.

Nothing goes to the agent until you tap `Send`. Back returns to the file.

### Check Apps on the phone

`Apps` lists the selected server's apps. Tap an app to use its interface. Apps without an interface open their tools.

Tap the gear beside an app to check recent runs, inspect tools and connections, or pause and resume triggers.

To run a tool on the phone, open it under `Tools`. Enter JSON input, or leave `{}` for a tool that takes no input. Tap `Review call`, check the input, then tap `Run tool`. If the server asks for confirmation, review the connections and permissions before you choose `Allow once` or `Decline`.

### Start a session

`New session` starts a session on the paired server.

1. Choose a project and checkout.
2. For a separate Git branch, turn on `New worktree`. Uncommitted changes stay in the original checkout.
3. Tap the line under the title to choose the model, effort and [permissions](/docs/permissions/). `Default` uses the setting of the node.
4. Write your prompt and tap `Send`. [Shared content and prompt links](#share-to-caudra) open as drafts.

Caudra creates the worktree only when you start. If the session fails to start after that, retry in the new worktree.

This device remembers the model, effort and permissions for each node. It keeps a separate effort for each model. If a node no longer offers the model you chose, new chats use its default until the model returns. If the session does not confirm a choice, Caudra returns your prompt to the composer and asks you to check `Controls`.

Choose [Incognito](/docs/sessions/#incognito-sessions) for a read-only chat that stays on this device only while the app runs. Going back keeps the chat open. Discard it to clear the conversation and draft.

An incognito chat starts with the model and effort you last chose. Tap the line under its title to change them for the next question. `Permissions` switches between `Ask` and `YOLO` right away, including during an answer. The device remembers this choice for incognito chats only, so `YOLO` there does not change your other sessions. Older nodes do not offer effort or `YOLO`.

### Chat

A chat streams replies, reasoning, and tool calls as they run.

- Scroll up to read without following the stream. To follow it again, scroll back down to the end or tap `Jump to latest`. Sending a message also takes you to the end.
- Tap `Find in chat` to search the conversation.
- Review [permission requests](#approve-a-call) and questions in the chat.
- Tap `Stop` to end a running turn. `Queue next` holds a follow-up until the turn ends.

A long session opens on its latest messages. Scroll to the top to load earlier ones, including those from before a compaction, below a `Context compacted` divider.

### Check Git history from chat

For a session in a Git worktree, open `Review changes`, then `History`. Press Back to return to the chat.

### Prompt progress

While a provider reads a long prompt, the chat replaces `Working…` with `Reading prompt`, a bar, the percentage and the read speed. This works in regular, subagent, side and incognito chats.

- The lighter part of the bar is the share read from cache.
- Tap the line for token counts and an estimate of the time left.
- In a session with a task list, the bar takes the place of the step dots. Tap the line to see the counts above the steps.

llama.cpp reports this progress. Update the hub and its nodes to see it in side and incognito chats.

### Slow and failed requests

When a provider reports no progress and sends no answer within two seconds, `Working…` changes to say what the request waits for:

- `Waiting for Anthropic` until the provider responds.
- `Anthropic accepted the request` until its answer starts.
- `Anthropic is slow to respond` when the wait is longer than usual for this model.
- The reason and `retrying in 12s` after a failed request.

The time waited shows beside it. Tap the line for the model and these actions:

- `Send again` stops a slow request and sends it once more. The new request may lose its place in the provider's queue, and the provider may bill both.
- `Retry now` ends the wait after a failed request.
- `Switch model` lets another model take over the request.

Side and incognito chats show the status without the actions.

### Tool output

Tap a tool call to read its output in chat, in a subagent conversation, or in a side answer. Tap its line again to close it.

- Expand a `batch` or `code` call, then tap a call inside it to inspect that result.
- Swipe left on a tool call and choose `Execution details` for timing, the working directory, and the exit code when available.
- Edits show a diff for each file.
- Shell calls show the command and separate standard output from errors.
- Markdown keeps its formatting, and todo lists show each item's status.
- The [running work list](#background-work-and-subagents) opens a shell command's output while it runs.

### Read replies

Replies show images, links, code, and cards that you can tap.

- Tap a local image to see it full screen.
- While you scroll through an open card, its title stays at the top of the chat. Tap the title to close the card from there.
- File links open in the editor, and numbered footnotes open in a sheet.
- `Copy code` copies a code block.
- Tap a diagram to open it at a larger size. You can also view the source or export the diagram as a PNG.

### Artifacts

The `Artifacts` screen shows the pages, images and files of one session. Tap the gallery button at the top of a chat to open it. The button appears once the chat has an artifact or has earlier messages to load.

- `Made` and `Attached` are on by default. Turn on `Viewed` to include what the agent only read.
- Pages that share a title count as versions of one artifact. So do the saved states of a workbook or a drawing.
- With more than 12 artifacts, a search field appears.
- The screen covers the messages that are loaded. Tap `Load earlier messages` below the artifacts to include older ones.

Tap an artifact to open it full screen, then swipe to see the next one. Tap `Version` at the top to open an older version. A page takes your taps after `Tap to interact`, and `Done` lets you swipe again.

Text files open as plain text, up to 512 KiB. The app cannot show workbooks, drawings, audio or video yet. Open the session in a browser to see them. Incognito chats have no `Artifacts` screen.

### Session notices

The chat shows what Caudra tells you and the agent, such as provider errors, a stopped turn, or a reminder that a shell command is still running.

- Tap a reminder to read all of it.
- Several reminders in a row share one line with their count and titles. Tap it to list them.

### Prompt queue

A line above the message box counts the waiting prompts, such as `2 queued`. Tap it to show them. A prompt's menu moves it up or down, switches it between `Guide` and `Up next`, or deletes it.

| Action | What it does |
| --- | --- |
| `Edit` | Opens the prompt in the message box. `Save` keeps its place |
| `Send now` | Releases a prompt from `Held until sent` |
| `Replace current run` | Interrupts the turn to run the selected prompt |

### Row and prompt actions

Swipe left on a chat row to open its actions. The menu follows your finger, so you can look at it and swipe back. Swipe right on a prompt or reply to quote it in the message box.

With TalkBack, use the row's actions menu. With a keyboard, focus the row and press `Shift+F10`. For a prompt or reply, the menu starts with the time it was sent or created. Messages from another day also show the date.

Choose `Review passages` in the main chat to comment on a prompt, reply, reasoning, tool input or loaded output. Tap a line. To include more lines, choose `Extend selection` and tap the other end. Tap `Add note`, write your comment and tap `Save`.

You can collect notes from several rows. Tap the pending note count above the message box to edit them. `Send to composer` adds the quotes and comments to your draft without sending it.

| Row | Actions |
| --- | --- |
| A reply | `Copy`, `Copy as Markdown`, and `Cite in composer`, which quotes the reply in your draft |
| A prompt | `Cite in composer`, `Edit`, `Fork before this prompt` and `Revert…`. The last prompt also has `Retry` |
| A reply, thought or finished tool call | `Fork here` and `Revert…` |
| A row in a subagent conversation | Copy and open actions only |
| A row in a side answer | Copy actions and `Cite in composer` |

The menu shows only the actions the session supports. You can fork before a prompt during a turn. The other changes wait until the turn and any open request are finished.

- `Edit` removes the prompt and everything after it from the conversation, and puts its text and attachments in the message box. It replaces your current draft and does not change files.
- `Retry` runs the last prompt again and replaces its reply.
- `Fork before this prompt` opens a new session that ends before the prompt, with the prompt in the message box. `Fork here` keeps the row you chose. The original session stays as it is. PDF attachments do not come along, so attach them again. See [Fork boundaries](/docs/sessions/#fork-boundaries).
- `Revert…` moves the [conversation, the files or both](/docs/sessions/revert/) back to that point. `Undo the last revert` stays in the menu until another prompt starts. In a chat without messages, it is above the message box.

### Finished plans

`Plan ready` means a plan is waiting for you. Open the chat to read the plan, then choose what to do above the message box. Tap `Plan complete` to hide or show the choices.

| Choice | What it does |
| --- | --- |
| `Implement plan` | Switches the session to Build and runs the plan in it |
| `Clear context and implement` | Runs the plan in a new session, opens that session, and switches this one to Build |
| `Refine plan` | Hides the choices and moves to the message box, so you can say what to change |
| `Ask about the plan` | Opens a [side question](#side-questions) and leaves the plan waiting |

While the keyboard is open, only the title shows. The plan waits until you implement it, send a prompt, or switch the session out of Plan. The [web UI](/docs/serve/chat/#finished-plans) lists the other cases.

### Side questions

A side question asks about the conversation without adding to it. The main turn continues.

- Tap `Side question` or send `/btw` and a question. While a question form is open, `Side question` opens the conversation about that form.
- For a summary, tap `Catch me up` in the side question sheet, or send `/catchup` with an optional topic.
- The `Side question` sheet shows the thread as one chat. Each question is a prompt, followed by its answer and the read-only tools it runs. Its title and follow-up box stay in view as you scroll.
- `Stop` ends a running answer. `New thread` starts again without the earlier questions. `Forget` also closes the sheet.

On servers that support [side question summaries](/docs/serve/chat/#summaries-from-side-questions), the next step depends on where you opened the thread:

| Opened from | How to use the answer |
| --- | --- |
| Chat | Choose `Summarize for chat`, then `Use in chat` to add the summary to your draft. |
| `Ask about the plan` | Choose `Refine plan`, then `Use in chat` to add the requested changes to your draft. |
| `Ask about this` or `Suggest an answer` on a question | Choose `Apply to form` to fill in the suggested answers. The reason for each answer goes into the form's note. Check or edit the answers and the note before you send them. |

`Suggest an answer` works without asking anything first. Forms from MCP servers and requests for secrets do not offer it.

### Chat controls

Tap `Controls` to change the session settings the server offers. `Notifications` lets you [silence a session](/docs/mobile/push/#snooze-mute-and-quiet-hours). Tap the bell in the chat to [follow live progress](/docs/mobile/push/#live-progress-on-android).

### Background work and subagents

Tap the count beside `Controls` to see running subagents and shell commands. Choose a command to read its output, or a subagent to follow its conversation and tool calls.

You can also open a subagent from the call that started it. Swipe between sibling agents. Back returns to the parent chat and its draft.

- `Send guidance` sends a message without interrupting the agent.
- `Interrupt and redirect` stops the current step and gives the agent new instructions.
- To stop a subagent, select the stop action and confirm.

### Composer and session controls

On Android, tap the microphone in an empty message box to dictate a prompt. The text appears in the box for you to check and send. Your phone's speech service does the recognition and may process the audio online, so incognito chats have no microphone. The button is missing if the phone has no speech service.

Use `Attach file` to add an image, a PDF, or a UTF-8 text file. You can also [share files to Caudra](#share-to-caudra) from another app. Use `Controls` to choose among the modes, models, and [permission settings](/docs/permissions/) available to this session.

You can choose the model and effort for your next prompt while the agent works or waits for an answer. Wait until the session is idle to change its mode or permissions.

Tap a thumbnail to zoom in, a PDF to turn pages, or a text file to preview it. You can preview attachments before sending, in queued messages and in chat. Older messages may have only a file label if the hub no longer has the attachment.

### Devices and archived sessions

Tap the hub name, then `Settings` to change notifications, terminal text size, or chat preferences. Use [Devices in the web UI](/docs/serve/sign-in/#devices) to revoke a sign-in.

`App lock` requires a strong biometric or your Android screen lock to access saved hubs and their nodes. It needs Android 11 or later and a hardware-backed key. Choose how soon to lock after leaving Caudra, or tap `Lock now`.

`Privacy` controls screenshots and notification previews separately. By default, Android can take screenshots outside incognito chats and notifications show titles and details. Turn on `Screen security` to block screenshots and hide Caudra in Recents.

Tap `Archived` in `Sessions` to find sessions you archived. Swipe one either way or tap `Restore` to bring it back.

### Spaces

Once the hub has [spaces](/docs/spaces/), `Spaces` in the hub menu shows what each one spent. You can pause or resume a space and raise its budget there. A chat works in the space of its folder's project.

When a space blocks a tool, the card has a button that allows it. If the space refused a command that only reads, such as `git log`, another button allows read-only commands and leaves all others blocked.

A spent [budget](/docs/spaces/limits/#set-a-budget) waits in the [inbox](#inbox). Tap it to open `Spaces` and raise the budget there, or tap `Continue tomorrow`, `Continue next week` or `Continue next month` to let the work wait until the budget starts over.

### Approve a call

For questions, choose an answer or tap `Write another answer`. `Add note` lets you include context for the agent. The buttons stay at the bottom as you scroll. If you skip an optional question, `Review answers` shows what you left blank before you send.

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

The sheet offers to allow the call only when it shows the whole request in a form you can read. It shows `Review this call in the web app to allow it.` instead for a request with any of these:

- A command or target longer than 60 lines
- More than 3 blank lines in a row
- A character that does not show
- A number the phone cannot hold exactly

To remember a decision, choose its lifetime and confirm. When the phone cannot show the scope, deny the call or review it in the web app. Answers do not wait in the offline queue.

### Review a turn

Read the reply and expand tool calls to see the edits made during the turn. For Git projects, `Review changes` shows the checkout and its history. The working tree may also contain changes from outside the session.

### Hand work to Caudra

Open `Workspace` > `Projects`, choose a checkout and tap `Board` to manage its [cards](/docs/board/). Swipe between lanes or tap a lane name. The edges of adjacent lanes stay in view. The board includes empty and done lanes and hides archived cards.

- Tap `+` in a lane to create a card. Give it a title and optionally add a description and labels.
- Tap a card to edit it, move it to another lane, or move it up or down in its lane. `Delete` asks for confirmation and leaves linked sessions intact.
- If someone else edits the card while you work, compare their version with yours. `Reapply my edits` keeps the fields you changed and takes the rest from the hub. Review the result before you tap `Save changes`.
- Tap `Refresh` to get changes from other devices or agents.

You can also start a session from a card or an assigned issue:

1. In `New session`, choose a project, then tap `Board`.
2. Tap an open card, then `Start session` or `Start in new worktree`. For an issue from a [connected code host](/docs/integrations/), tap `Issues`, then `Hand to Caudra`.
3. Review the checkout and message in `New session`.

| Source | Action |
| --- | --- |
| Board card | Edit the [card prompt](/docs/board/#start-a-session-from-a-card), then tap `Start and send`. The app links the saved session to the card. |
| Issue | Tap `Open chat` to put the title, link, and body in the composer. Edit the draft there before sending. |

A card's session stays on its machine and in its project. If the checkout disappears, the app tells you why it cannot start the session. If the card or issue changes, review the update and confirm again. The app keeps your edits to the card prompt.

### Move a session from the TUI {#move-a-session-from-the-computer}

`Session in use` means the hub could not open the session because another process or connection had it open. Try `Reconnect`. If it stays in use, close the session in the terminal that holds it, then reconnect. When the hub offers a transfer, you can also [move the session to the server](/docs/serve/composer/#take-over-a-session) in the web app.

A [linked TUI](/docs/serve/link-tui/) can serve a session directly. It does not need to move the session first.

### Computers

Tap `Computers` at the top of `Home` to see the computers of your hub and its linked machines. Open one to [run Caudra inside it](/docs/computers/sessions/). You can turn Caudra on, choose its models and limits, start or continue a session, and read the copies your hub keeps while the computer is off. Start disposable computers from the web app.

### Terminals

The app opens shells on the server and its linked machines. The shell keeps running when you leave the terminal or put the app in the background. When you come back, the app replays the screen but does not repeat clipboard writes, bells, or notifications.

Tap `Terminals` at the top of `Home`. Choose an existing terminal or tap `New shell` and choose a directory. To stop a shell, swipe it left or tap its close button, then confirm.

Tap the title in an open terminal to switch shells. Pinch to resize text. Set the default size under `Settings` > `Terminal`.

### Terminal keys and typing

The two rows below the terminal include `Esc`, `Tab`, `Ctrl`, `Alt`, navigation keys, and `Enter`.

- Hold a key with a second label to enter that label, such as `~` on `Esc` or `Shift+Tab` on `Tab`.
- `Ctrl` and `Alt` apply to the next key you type. Hold either to lock it until you tap it again.
- Hold an arrow or a page key to repeat it.

| Button | Action |
| --- | --- |
| Clipboard | Types the phone's clipboard into the shell |
| `Enter` | Sends `Enter`, or `Alt+Enter` after `Alt`, without raising the keyboard |
| Keyboard | Shows or hides the keyboard. Tapping the terminal or a key leaves it down |
| Pencil | Opens `Compose` for autocorrect or voice typing |

In `Compose`, `Insert` types the text into the terminal and `Send` also presses `Enter`.

### Terminal selection and clipboard

Touch and hold text to start a selection. The selection bar offers `Copy`, `Paste`, and `Select all`.

When a terminal program asks to copy text to your phone, choose `Allow once` or `Don't allow`. Programs cannot read your clipboard.

### Usage

Check provider quotas and usage in the TUI with `/usage`.

### Inbox

`Inbox` at the top of the home screen lists what waits at the hub, grouped as in the [web UI's inbox](/docs/messaging/web/#the-inbox-in-the-web-ui). It updates when the inbox changes.

| Item | Actions |
| --- | --- |
| A commission that waits for approval | `Review` opens `Commission details`, where you approve it or reject it with a reason |
| A commission that failed | `Dismiss` removes it |
| A held message | `Review` shows its text, then `Release` or `Reject` it |
| Paused group work | `Retry` or `Cancel` |

`All commissions` lists the hub's commissions. Choose one to review it or send guidance.

### Share to Caudra

Choose `Caudra` in another app's share menu, then choose a destination:

- `Add to chat` puts the shared text or supported files in a draft. Choose an existing chat or `New session`. Review the draft before sending it.
- `Upload to project` lets you choose a project and folder. Review the file names before you tap `Upload here`.
- `Upload and add paths to chat` puts the uploaded files' paths in a draft.

Links open the app with a draft, and never send it.

| Link | Opens |
| --- | --- |
| `caudra://new?prompt=Review%20the%20tests` | `New session`, with a draft for the chat you start |
| `caudra://n/<node>/s/<session>?server=<server-id>` | An existing chat on a particular paired server. Add `&prompt=<encoded-text>` to fill its composer |

Touch and hold the Caudra launcher icon for `New session` and up to three recent chats on the selected server.

### Add the home screen widget

On Android, the `Ask Caudra` widget starts a chat from the home screen.

1. Touch and hold an empty part of the home screen, then tap `Widgets`.
2. Find `Caudra` and drag `Ask Caudra` to the home screen.

The widget has three buttons:

- `Ask Caudra` opens a new session with the keyboard ready. It uses the model, effort, and permissions you last chose for a new session.
- The two arrows open a new session like the last one you opened. It starts with the model, effort, and permissions that session had when you last viewed it on this phone. This includes YOLO, which shows above the composer before you send anything. Plan mode does not carry over. If the project is gone, the new session uses your usual settings.
- The crossed-out eye opens a new [incognito](/docs/sessions/#incognito-sessions) chat, or returns to the one you have open.

All three use the selected hub and the project of the last session you opened. If App lock is on, unlock the app first.

### Open Caudra from anywhere in Android

Each of these opens a new session on the selected hub with the keyboard ready. Caudra never sends anything until you tap `Send`.

- **Assistant gesture:** In Android's settings, open the default apps and choose `Caudra` as the digital assistant app. Then swipe up from a bottom corner, or hold the power button if your phone uses it for the assistant. Caudra replaces the current assistant for these gestures. It does not listen for a wake word or read your screen.
- **Selected text:** Select text in another app and tap `Ask Caudra` in the menu that appears. It may be behind the three dots. The text goes into the draft of a new session, after anything you already wrote there. If the hub is offline, the text waits in that draft.
- **Quick Settings:** Edit the Quick Settings panel and add the `Ask Caudra` tile.

After you force-stop Caudra, open it once before you use the gesture.

### Offline sending and saved chats

A message you send while disconnected waits above the composer, and goes out when the chat reconnects.

- `Edit` puts a waiting message back in the composer, and `Cancel` removes it.
- Waiting messages go out in order. A retry does not start a second turn.
- On an older server, a message that may have gone out before the connection dropped waits for you to `Resend` or `Cancel` it.

`Keep offline previews` under `Settings` > `Storage` is on by default. It saves the session list and the last messages of the chats you opened most recently on the phone, so both appear while the app connects. Tool output, attachments and incognito chats are never saved. Turn it off to remove the saved copies. Forgetting a hub also removes its drafts and queued messages.

### Export diagnostics

The native Android app does not export a diagnostics report. For a connection problem, check `Last address` under `Settings` > `Connection`. For missing alerts, [send a test notification](/docs/mobile/push/#check-notifications).

## Push notifications

The server can send the phone a notification when a session needs you, and show live progress on Android. See [Push notifications](/docs/mobile/push/).
