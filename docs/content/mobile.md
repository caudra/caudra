---
title: "Mobile app"
description: "Follow and steer sessions from your phone, and get a notification when a session needs you (experimental)."
---

The Caudra app signs in to a running [`caudra serve`](/docs/serve/) like a browser does. It lists the server's sessions, streams chats, answers permission requests and questions, and opens files, changes, and terminals. With push turned on, the server notifies the phone when a session asks for permission, waits for an answer, has a plan ready for review, finishes its turn, or stops with an error.

## Install and upgrade on Android

The app is experimental. The Android APK is shared with testers and is not yet in an app store. Open the APK on your phone to install it. The iOS app comes later.

To upgrade, open the new APK in the system installer or run `adb install -r caudra-dev-arm64.apk` from your computer. Install over the same app using an APK signed with the same key. This keeps your pairing, follows, and waiting messages. Do not uninstall first.

## Pair a server

On the computer that runs your sessions, choose how the phone will reach it:

- For access away from home, run `caudra mobile setup` and choose [Connect](/docs/connect/) for a private HTTPS address.
- On a trusted network, run `caudra mobile setup --lan IP`, replacing `IP` with the computer's LAN address. Join the same network on your phone. Traffic on this address uses plain HTTP.

Setup asks which experimental features to enable and whether to start the server at login. Restarting the server stops its sessions. When the QR code appears, tap **Scan QR code** in the app. To get a fresh code, run `caudra serve pair` or enter `/pair-phone` in the TUI.

If the camera is unavailable, paste the sign-in link into **Pair a server** and tap **Sign in**. A link signs in one device, once, within 5 minutes, as [Another device](/docs/serve/#another-device) describes.

The app keeps its sign-in in the phone's encrypted storage. [Devices](/docs/serve/#devices) lists it as `Caudra app on Android`. In **Settings**, **Sign out** in a server's **⋮** menu signs the phone out and forgets the server. Signing the phone out in **Devices** works too, and the app then asks for a new link.

The server's name at the top of the home screen opens the paired servers to switch between them, and **Add server** there pairs another. The app names a server by the name the server gives itself, its host name until someone renames it for every device in [Nodes](/docs/serve/#linked-processes-experimental) or **Linked machines**. To pick a name only this phone uses, choose **Rename…** in the server's **⋮** menu in **Settings**. **Use the server's name** in the same sheet goes back.

One server is one entry, whichever address you paired it at. If you pair a server the app already has, for example first over Tailscale and then at its connect address, the app keeps the new sign-in and adds the old entry's addresses, waiting messages, and drafts to it. It signs the old device out of the server, so notifications arrive once. When the server cannot confirm that sign-out, the app says so, and you can sign the old device out in [Devices](/docs/serve/#devices). The app matches a server too old to send its ID at sign-in only by host name. When two entries you paired earlier reach one server, **Paired servers** in **Settings** says so, and **Merge** keeps the entry that reached the server last, with the other's addresses, waiting messages, and drafts. A merge keeps the name you gave the kept entry, else the name you gave the other one.

## Addresses

After it signs in, the app asks the server for every address that reaches it: its addresses on local networks, its Tailscale addresses, and its connect address while connect is on. The server never lists loopback addresses. The app asks again each time it reaches the server.

When it starts, or after it lost the server, the app first tries the address that worked last. Then it tries the local and Tailscale addresses, waiting up to 3 seconds for each, and then the connect address, waiting up to 10 seconds. A phone paired at home therefore reaches the server through the relay when you leave. After you [rotate the connect address](/docs/connect/#rotate-the-address), the app learns the new one the next time it reaches the server at a local or Tailscale address. A phone that reaches the server only through connect must pair again, and the warning on the home screen offers **Pair again** when the connect address fails its secure connection.

While the app uses the connect address and is open, it checks the local and Tailscale addresses again in the background: 5 seconds after it picks the relay, then after 30 seconds, waiting twice as long after each check that fails, at most 10 minutes. It stops while the app is in the background, and starts over after a network change or when you open the app again. When an address passes the pairing-key check below, the app moves there, and its chat and terminal sockets open again as they do after a network change. Linked nodes pick addresses the same way, as [Address fallback](/docs/connect/#address-fallback) describes.

The line under the server name on the home screen, the line under a chat's title, and the server's card under **Paired servers** in **Settings** show how the phone reaches the server: **LAN**, **Tailscale**, **Direct**, **Relay**, or **This machine**, with `· QUIC` when its sockets run over HTTP/3. Tap it, or choose **Connection** in the server menu, to see the address, the protocol, and whether the app is checking for a closer address, already uses the closest one, or reaches the server only through the relay. **Reconnect** there tries the addresses again, closest first, and opens the chat and status sockets again.

Under **Addresses**, the server's card in **Settings** lists every address the app knows for the server, the connect address and the addresses a merge added among them. Each row shows the kind, **Direct**, **Tailscale**, or **caudra connect**, and the host. **In use** marks the address the app reaches the server at, and **Last used** marks it while the server is out of reach. Tap a row to copy the address.

On Android, the app opens the sockets that carry chats and terminals over HTTP/3 when they go to a connect address on the hosted relays. When the app cannot send a socket's opening over QUIC within 3 seconds, such as on a network that blocks UDP, the socket opens as a WebSocket instead. Later sockets to that address do the same until the phone changes networks. Once the opening went out, a failure, or no answer within 10 seconds, closes the socket without a WebSocket attempt. When the phone changes networks, the app closes its chat sockets and opens them again, as it does when it wakes.

When the server has [direct connections](/docs/connect/#direct-connections) on and the Android app reaches it at a local or Tailscale address, the app opens chat and terminal sockets over QUIC at that address, under the connect address's name and certificate. The home screen then shows **LAN · QUIC** or **Tailscale · QUIC**. When QUIC does not answer within 3 seconds, the sockets open as WebSockets at the same address and never go through the relay. Later sockets do the same until the phone changes networks.

When the server has direct connections on and the Android app's sockets reach it over QUIC through the relay, the app asks the server to punch a hole and punches from the same socket. Once a punch gets through, later chat and terminal sockets open at the server's public address, still under the connect address's name and certificate, and the home screen shows **Direct**. Other requests keep using the relay. A punch never starts while the app reaches the server over a local or Tailscale address. A round that gets no hole is tried again after 15 seconds, waiting twice as long after each failure, at most 10 minutes. After a network change, the app opens sockets through the relay again and punches anew. The iOS app always uses the relay.

A private address such as `192.168.1.20` can belong to another computer on another network. So the server must prove it is the one the phone paired with before the app sends its device token there. The sign-in answer gives the app a pairing key, which is separate from the token. Each time the app picks an address, again after it returns from the background, and again after any change the phone reports about its network, it sends a random challenge that only its server can answer with that key. The server answers only for an address the connection itself shows. That is the IP address and port the challenge arrived on, the connect address when the challenge came through the relay, or loopback and `localhost` when the challenge arrived on loopback. A host that forwards the challenge to your server from another address therefore fails the check. Origins, host names, and IP addresses that `[serve] allowed_origins` or `allowed_hosts` lists pass as configured, so list only addresses that reach this server.

Behind a port forward, such as a router or Docker publishing the server's port, the challenge arrives on another address than the one the phone uses. The app then reports that the server cannot tell the address is its own. Add the address the phone uses to `[serve] allowed_origins`. A router that forwards a public port to the server's private address has another effect. Anyone who reaches the public port gets answers for that private address, so a host at the same private address on another network can relay the phone's challenge to your server and pass the check.

The app skips an address that fails the check, redirects, or does not know the challenge, and reports that another server answered there. It loads chat images itself, only from an address that passed, and shows a cached chat's images as unavailable until one does. A network change makes every address reached over plain HTTP pass the check again before the next request. An HTTPS address keeps its check, because the phone verifies its certificate on every request. Only a 401 from an address that passed since the app last returned from the background or saw the network change signs the phone out. If the app cannot read the pairing key it kept, it sends the token nowhere and asks you to pair again.

A phone paired before this check has no pairing key yet. It fetches one once, from the address it signed in at or from the connect address. Until it has one, it sends its token only to those two addresses, and only they can sign it out. It never uses a local address it found on its own, and it asks you to pair again when no other address answers. A phone that an earlier version of the app signed in has no saved sign-in address, so without Connect it must pair again. A server older than this check gives no pairing key, so the app reaches it only at the address it signed in at or its connect address. Update `caudra serve` to use its other addresses.

When the server makes a new `pairing.key`, it warns at startup that phones paired with it must pair again. When it cannot open `pairing.key`, for example because a parent of its state directory is writable by your group, it says why at startup. Browsers still sign in, but a phone can neither pair with it nor check it, and the app says that the server cannot open its pairing key. Fix what the warning names, then restart the server.

If you cancel a pairing after the server already signed the phone in, the app signs that device out only at an address that already passed the check. Otherwise the device stays in [Devices](/docs/serve/#devices) until you sign it out there or it expires.

The check keeps the token away from the wrong server. It cannot hide plain HTTP from someone who intercepts traffic to your server, so use [Connect](/docs/connect/) or Tailscale on networks you do not trust.

If the secure connection fails after you turn on Connect, allow a few minutes for the certificate. If the server refuses the origin, try a fresh pairing link or check `[serve] allowed_origins`. The app also reports timeouts and sign-outs. For a sign-out, tap **Pair again**. When you connect to an older server, the app warns if the version is too old and explains which controls need an upgrade.

## Use the app

- **Sessions.** The home screen opens on **Needs you** when a session waits for an answer, an approval, or a secret, and on **All** otherwise. **Working** lists running turns, and **Finished since you looked** lists sessions that changed after any of your signed-in devices last opened them. Tap the active filter again to return to **All**. A waiting row says what it waits for and how long it has waited. Other rows show the first line of the latest reply, then the project, branch and machine. A session that works or waits for you shows its plan below as a line of dots around the current step, as many as the row holds: green for done, amber for in progress. Stacked dots at either end stand for the steps that do not fit. Tap the line to list every step. The spinner of a working session is violet while its agent builds and pink in Plan mode, where its status reads **Planning**. A finished row has a button that opens its [turn receipt](#review-a-turn). Search finds words in titles and transcripts. **Group** sorts rows by project or by machine. Swipe a row left to archive it or right to pin it, and tap **Undo** to take it back. While the live status reconnects, a banner warns that the status may be out of date. Pull down the list to reconnect. The app tries the addresses again, closest first, opens its sockets again, and reloads the lists. After you answer a session, the chat offers the next one that waits. Tap a session to open its chat. Running [terminals](#terminals) list above the sessions. In **New session**, choose a project and model. If you have several machines, instances, or worktrees, choose where to run it. A worktree that a session added sits indented under the worktree where that session worked when it added it, with the session's name and status. **Start session** opens the chat.
- **Chat.** Replies, reasoning, and tool calls stream as they run. Notices that Caudra shows the model, such as the environment, the mode, and memory updates, fold into one stacked card when several come in a row. Tap the card to list each notice. A clock above the message box shows the elapsed time. When the turn ends, its footer shows how long it took. Tap **Copy response** there to copy the turn's replies. [Permission requests](#approve-a-call) and questions open as sheets. **Stop** ends a running turn. **Next** sends a follow-up after the turn ends, and **Guide** adds it before the next model request. **Retry now** skips the wait before an automatic retry. If a server restart cuts off a turn, a notice says whether its tasks restarted and what your next prompt does.
- **Find your place.** Scroll up to read without following new output. **Jump to latest** resumes following. Use **Find in conversation** in the header to step through matches, or **Conversation turns** to jump to a prompt. If you scroll past the header of an expanded row, tap its pinned bar to return to the header or **Collapse** to close the row.
- **Tool output.** Tap a call to read its output in chat, in a subagent conversation, or in a side answer, and tap its line again to close it. Expand a `batch` or `code` call, then tap a call inside it to inspect that result. Edits show a diff for each file. Shell calls show the command and separate standard output from errors. **Open output** on a shell call, in its action sheet, or on a command in **Tasks** opens the command's output in a sheet of its own, which updates while the command runs. Its header shows the command's status, an icon for whether it runs in the background, and its elapsed time. **Show in chat** scrolls to the call, opening the subagent's conversation first when a subagent ran it. The **⋮** menu copies the command or its output and opens a background command in **Tasks**. While a command holds up its turn, it also offers **Move to background** and **Stop command**, which asks first, on a server that offers them. Markdown keeps its formatting and todo lists show each item's status. For a large event, **Load details** fetches its output. Tap a decision chip to open **Decisions** and read the outcome and timing, including for a call inside a batch.
- **Reading replies.** Tap a local image to see it full screen. File links open in the editor and numbered footnotes open in a sheet. Tap **Copy code** to copy a code block. Code blocks and the commands in tool cards are coloured by language, and the body of a heredoc, such as the lines after `python3 - <<'PY'`, takes the colours of the program that reads it. A **Review** card pairs each quoted passage with its comment. Tap a document card to open it. For example, a PDF opens in the phone's viewer.
- **Prompt queue.** Above the message box, a line counts the waiting prompts, such as `2 queued`. Tap it to show them. Open a prompt's menu to move it up or down, switch between **Guide** and **Up next**, or delete it. **Edit** opens it in the message box and **Save** keeps its place. **Send now** releases a prompt from **Held until sent**. **Replace current run** interrupts the turn to run the selected prompt.
- **Row actions.** Touch and hold a row to open its action sheet. A short swipe left reveals **More**, which opens the same sheet. With a screen reader on, **More** appears below the row. For a reply, choose **Copy** or **Copy as Markdown**. **Cite in composer** quotes a prompt or reply in your draft. In subagent conversations, the sheet offers only copy and open actions. In side answers, it offers copy actions and **Cite in composer**.
- **Prompt actions.** From a prompt's sheet you can retry it, fork before it, or choose **Edit** to remove it and everything after it. The prompt replaces your draft. **Revert…** asks whether to restore the conversation, the files, or both. **Undo the last revert** reverses it until another prompt starts. The sheet lists only the actions the session supports.
- **Finished plans.** When a turn in Plan ends with a plan, a **Plan complete** card above the message box offers three choices. **Implement plan** switches the session to Build and runs the plan. **Clear context and implement** asks first, then starts the plan in a new session. **Refine plan** hides the card so you can keep working on the plan in the message box.
- **Side questions.** Send `/btw` and a question to ask about the conversation without adding to it. For a summary, tap **Catch me up** in **Controls** or send `/catchup` with an optional topic. The **Side question** sheet shows the thread as one chat. Each question is a prompt, followed by its answer and the read-only tools it runs. **Stop** ends a running answer. Its title and follow-up box stay in view as you scroll. The main turn continues. **New thread** starts again without the earlier questions. **Forget** also closes the sheet. The [web UI's side questions](/docs/serve/#chat) work the same way.
- **Controls.** The chat's header holds **Find in conversation** and **Controls**, plus **Follow** when [live progress](#live-progress-on-android) is on. **Controls** opens **Catch me up**, **Changes**, **Turn receipt**, and **Terminal**. Its **Rename session** row renames the session, and **Keep screen on** keeps the display on while a chat is open and the app is in the foreground. It also [silences the session's notifications](#snooze-mute-and-quiet-hours), opens its todo list, its background work, and its latest prompts, and offers **Undo the last revert**.
- **Full screen.** **Full screen** in **Controls** hides the header and the system bars, and the chat reaches the top edge of the screen. On Android, swipe in from an edge to show the bars for a moment. Back leaves full screen for this chat only, so the next chat still opens in full screen. **Exit full screen** in the top corner turns it off for later chats too, and the button beside it keeps the screen on. **Chats** in **Settings** sets both for every chat, and **Terminal** does the same for [terminals](#terminals).
- **Where you left off.** When the phone stops the app, or you swipe it away, the app opens again on the chat or terminal it showed last, with the session list behind it. A link or a share opens its own page instead.
- **Background work.** **Tasks** lists the session's subagents and shells, each with its latest report and a button that stops it while it runs. **Hooks** lists the session's [hooks](/docs/hooks/), each with its state, such as **Needs approval** and why. Arm or disarm each hook, or pause and resume them all. With [agent messaging](/docs/messaging/) on, **Remote commissions** lists the commissions the session's agent requested, with **Watch** on each one a machine has started.
- **Subagents.** A subagent's card in chat shows its label, status, and elapsed time, one line of its latest activity, and **Open conversation**. **Details** holds its brief, steps, how it ended, and its report. A background shell's card offers **Open in Tasks**. Tap **Open conversation**, or a subagent's row in **Tasks**, to open its conversation. Above the subagent's name, **Main** returns to the session, and the name of each subagent that started this one opens its conversation. Below the name, the header shows the subagent's status, model, tool calls, and elapsed time. **Show in chat** in the header scrolls the conversation that started the subagent to its call. **Processing prompt** shows how much of the prompt the model has read. Tap the todo count to see the subagent's own list. **Subagent actions** in the header holds **Move to background**, **Retry now**, **Model**, and **Stop subagent**, which asks first. When offered, **Move to background** lets the main turn continue without waiting for the subagent. The message box at the bottom guides the subagent. **Send guidance** queues your message, and **Replace…** under **More ways to send** asks first, then stops its turn and starts a new one with your message. The conversation shows when the subagent takes the guidance. When the subagent takes no guidance, such as after it finished, the box stays and a line under it says why. Each turn ends with a footer, as in the main chat.
- **Activity.** While subagents or shells run, a chip beside the activity line above the message box counts them, such as **2 running**, with badges such as **1 waiting** and **1 failed**. With only armed hooks, it reads **Activity**. Tap it for the **Activity** sheet, which lists **Running subagents**, **Shells**, **Subagents waiting for you**, and **Hooks**. Rows show each subagent's and shell's status and elapsed time, with a stack of layers for work in the background and an hourglass for work the turn waits for. A subagent row opens its conversation, a shell row opens its output, and the **Hooks** row opens **Tasks** at its **Hooks** section.
- **Composer.** Type `/` for commands or `@` to mention a file or session. **Attach** offers **Camera**, **Photos**, and **File**. Each attachment shows above the message box with an estimate of the tokens it adds, and its **×** removes it. Tap a quote or text attachment to read and edit it before you send. Tap a file mention to see its path, or a PDF to see its size.
- **Session controls.** A row of buttons above the message box shows the model, effort, Plan or Build, and the permission mode. Each opens a sheet of choices, and a choice applies to the next prompt. While a turn runs, the model or effort sheet stays open after a choice, and **Switch now** moves the running turn to it from its next request, where the session supports it. The **Goal** button sets, replaces, or clears the session's goal and shows its status. The **Autopilot** button turns autopilot on or off. The row shows only the controls the session offers, and a held or closed chat keeps only its usage. Scroll it sideways when it holds more buttons than fit.
- **Changes, Terminal.** **Changes** and **Terminal** in **Controls** open the files each turn changed, as diffs, and a [terminal](#terminals) in the session's directory. A file in a tool card or in **Changes** opens in an editor.
- **Devices and archived sessions.** **Settings** opens **Usage**, **Terminals**, **Archived sessions**, and **Devices** for the server the home screen shows. **Devices** lists the devices signed in to it, each with how it reaches the server, as [Devices](/docs/serve/#devices) in the web UI shows it. **Linked machines** below lists the server, marked **Hub**, with how many processes on its own machine link to it, then the paired [linked nodes](/docs/serve/#linked-processes-experimental), whether each is online, and how each linked process reaches the server. The rename button on the server's row or a paired machine's row changes its name for every device. In another device's **⋮** menu, **Details** shows when it signed in, was last used, and expires, and **Sign out** asks first. That device then needs a new sign-in link. **Archived sessions** lists the server's archived sessions with **Unarchive** on each row and **Delete** in its **⋮** menu. **Delete** asks first, and you cannot undo it.

### Approve a call

A permission request opens a sheet that names the asking agent, asks about the call the way the terminal prompt does, such as **Allow shell command?**, and shows what the call would do. A tool Caudra does not ship keeps its name in the title. A shell command appears in full, with its working directory. A file edit appears as a diff, and a file write as its whole content, marked **Whole file**. When an edit adds or removes the line break at the end of the text, a line under the diff says so. Below that, the sheet shows the rest of the tool's input under **Other input**, the server's notes on the call, and each target in a block of its own, such as **Run command** with its working directory. When every command runs in the same working directory, the sheet shows it once, under the command. A target that is the shown command, word for word, with nothing else to say, does not appear again. Under **Scopes**, it lists any scope that no target shows, as its command and working directory. Blocks keep their line breaks. A command, target, or diff over several lines says how many it has. The buttons stay in view. If the request does not fit on screen, scroll to the end before choosing **Allow once**. A block too long to show ends with a note such as `And 12 more lines.`

The sheet offers to allow the call only when it shows the whole request in a form you can read. It does not offer it for a command or target longer than 60 lines, with more than 3 blank lines in a row, or with a character that does not show, or for a number the phone cannot hold exactly. Otherwise it says **Review on the computer to allow this call.** To remember a decision, choose its lifetime and confirm. When the phone cannot show the scope, deny the call or review it on the computer. Answers do not wait in the offline queue.

### Review a turn

Open **Turn receipt** from **Controls** in the chat or from the button on a finished session row. Pull the receipt down, or tap **Refresh** in its header, to read it again. The receipt shows how the turn ended and which files it changed. Section headings stay in view as you scroll. Failed and cancelled turns label the last message **Partial output**. **Checkout at review** names the branch and commit the phone read when you opened the receipt. Expand an uncommitted file to read its current diff, even without a code host. A drawing or a workbook shows its change summary instead of hunks. Tap the summary to add a question about those changes to the session's draft. If the branch or commit changed, refresh the receipt first.

A linked pull request shows its review decision and checks. **Not run** means the host reported no checks. **Unknown** means the phone could not verify a result. **Stale** means the checks do not cover the checkout shown, for example because it has uncommitted edits. Tap a failed check or a diff hunk to add a fix request to the session's draft. Edit it in chat before sending.

### Hand work to Caudra

In **New session**, choose a project, then tap **Project queue**. It lists the open cards on the project's [board](/docs/board/) and, when a connected [code host](/docs/integrations/) serves the project's repository, the open issues assigned to you there. **Hand to Caudra** opens **New session** on the machine and in the checkout of the card or issue, and shows the message the session gets: the card's text and the board instruction from [Start session](/docs/board/#sessions), or the issue's title, link, and body. A card's session starts in a checkout of the card's project. If that checkout is no longer on the machine, **New session** says so and starts nothing. **Start session** puts the message in the new chat's composer, where you edit it before sending. Once the server saves the session, the app links it to its card. If the card or issue changed since you opened it, **Start session** shows the new text and starts nothing until you tap it again.

### Move a session from the computer

A session that a TUI on the computer holds open takes no prompts on the phone. Above the composer, a note names the holder and its process, such as `Open in a TUI (pid 1234)`. On Linux and macOS, the note offers two moves to the server:

- **Move to server** asks the TUI to let go once its current turn ends. The app shows the wait.
- **Move to server now** asks you first, then has the TUI stop the turn and the subagents it started.

The TUI saves the session and closes its tab, and the chat opens on the phone with everything the TUI saved. When the TUI keeps the session, for example because its workbench has unsaved edits, the note shows the reason and the session stays in the TUI. When the server cannot ask the holder, as on Windows or with an older Caudra, the note says so and offers no move. Close the session there, then tap **Open here**. [Move a session to the server](/docs/serve/#take-over-a-session) describes the move in full.

Sessions of a TUI [linked](/docs/serve/#link-a-tui) to the server need no move. The phone opens them through the TUI and steers them there. A session that the server closed to remove its worktree shows **Reopen**, which opens it from where the server moved it.

### Terminals

Open **Terminals** in **Settings** to see the server's shells. If you have linked machines, choose one under **Machine**. Each row shows a shell's directory, whether it still runs, and the progress its program reports. Tap a row to open the terminal. **End** in the row's **⋮** menu removes it, and asks first while the shell still runs. **New shell** starts a shell in a project or worktree directory you choose.

The terminal button at the top of the home screen also starts a shell. Choose a directory, and a machine first if you have linked machines, and the terminal opens. While shells run, **Terminals** at the top of the home screen's list shows each one with its title and directory, and its machine when you have linked machines. Tap a row to open the terminal, or **All terminals** to open **Terminals**.

The terminal's header shows the program's title, or its directory when the program sets no title. Tap the title to switch to another of the server's terminals. The list also offers **New terminal**, which starts a shell on the same machine in the shown terminal's current directory, and **All terminals**, which goes back to **Terminals**. **End** in the header stops the shell. **Keep screen on** keeps the display on while the terminal is open and the app is in the foreground. Pinch to change the text size. In a program that reads the mouse wheel, swipe sideways to scroll sideways, as on a touchpad. In a full-screen program that does not read the mouse, a sideways swipe presses the Left or Right arrow key.

The terminal follows the phone theme. Programs can ask whether it is dark or light and request updates when it changes. When a program reports progress, a bar runs along the top of the terminal.

**Full screen** in the header hides the header and the system bars, and the terminal fills the screen up to its top edge. The buttons in the top corner switch terminals, keep the screen on, and exit full screen. Back leaves full screen for this terminal only, and **Exit full screen** turns it off for the terminals you open next.

Below the screen, two rows of keys add what a phone keyboard lacks: **Esc**, `/`, `-`, **Home**, **End**, **Tab**, **Ctrl**, **Alt**, the arrows, **PgUp**, and **PgDn**. Swipe up on a key with a small second label for that key instead: `~` on **Esc**, `\` on `/`, `|` on `-`, Shift+Tab on **Tab**, and the previous or next shell prompt on **PgUp** and **PgDn**. **Ctrl** and **Alt** apply to the next key you type. Touch and hold one, or **Fn** while volume up shows it, to lock it until you tap it again. Hold an arrow or a page key to repeat it.

Beside the keys, four buttons sit in two rows. The clipboard button types the phone's clipboard into the shell, and the Enter button presses Enter, or Alt+Enter after **Alt**, without raising the phone's keyboard. The keyboard button shows or hides the phone's keyboard, and only that button raises it, so tapping the terminal or a key leaves it down. On Android, the phone's keyboard offers no word suggestions while you type in the terminal itself. The pencil button opens **Compose**, a field for text you write with autocorrect or voice typing. **Insert** types the text into the terminal, and **Send** also presses Enter. Several lines go in as one paste. Each terminal keeps its unsent text, even after the app restarts.

Touch and hold the terminal to select a word, then drag the handles to change the selection. In a program that takes the mouse, such as Caudra's TUI, touch and hold and then drag to select in that program. The program copies through OSC 52. The bar over it offers **Copy**, **Paste**, and **Select all**, and **Open** or **Open file** when the selection is a link or a file path. Tapping a web link asks before the app opens it in the browser. Tapping a file path opens the file in the app.

Programs such as tmux and Neovim use the clipboard through OSC 52. Under **Terminal** in **Settings**, choose **Ask**, **Always**, or **Never** for each server. **Programs may copy to the clipboard** starts at **Ask**. **Programs may read the clipboard** starts at **Never**, because the clipboard may hold a password. When the app asks, **Always allow** changes the setting to **Always**. After **Do not allow**, it stops asking for that terminal until the app quits. A program that may not read the clipboard gets it empty, so it never waits for an answer.

While the terminal is on screen, a bell or a program's notification shows as a short notice, at most once every 5 seconds.

The shell keeps running when you leave the terminal or put the app in the background. When you come back, the app replays the screen but does not repeat clipboard writes, bells, or notifications.

**Terminal** in **Settings** also opens terminals in full screen and keeps the screen on in them. On Android, it has these switches too:

- **Volume keys as Ctrl and Fn**, off at first. Volume down holds **Ctrl** and volume up holds **Fn** for the next key. With **Fn**, W, A, S, and D are the arrows, P and N page up and down, T is Tab, E is Escape, and the digits are F1 to F10.
- **Back sends Escape**, off at first. Back then stays in the terminal and in full screen, and the back arrow and **Exit full screen** still leave.
- **Haptic feedback**, on at first. The phone vibrates briefly for each key under the terminal and for a bell, when Android's touch feedback is on.

### Usage

Open **Usage** in **Settings** to see each credential's quota windows, reset times, and the age of its last reading. **Refresh** in the header, or pulling the screen down, asks the server for new readings. In a chat, the usage button above the message box shows how full the session's context is. On the paired server, it also shows the lowest remaining quota among the model provider's credentials when a reading is available. Tap it to open **Usage** with the session's totals. Linked nodes do not report quotas here.

### Inbox

With [agent messaging](/docs/messaging/) on, **Inbox** at the top of the home screen lists what waits at the hub, grouped as in the [web UI's inbox](/docs/messaging/#the-inbox-in-the-web-ui). It reads the hub again whenever the hub says the inbox changed. **Review** on a commission that waits for approval opens **Commission details**, where you approve it or reject it with a reason. **Dismiss** removes one that failed. **Review** on a held message shows its text, then **Release** or **Reject** it. **Retry** or **Cancel** paused group work.

**Show every commission** lists the hub's commissions, and **Show more** loads more of them. The **⋮** button on a commission opens **Commission details**. There, a commission that is accepted or in progress takes guidance, with **Interrupt its current step** to stop the assignee's current step, and **Cancel** asks for a reason.

**Watch** on a commission that a machine has started opens a read-only view of the assignee's work as it arrives. **Show whole conversation** adds the rest of the assignee's session, and **Show only this commission** goes back. **Commission details** shows the commission with its actions. Closing the view leaves the work running. [Commissions](/docs/serve/#commissions-experimental) describes the same view in the web UI.

### Share to Caudra

On Android, choose **Caudra** in another app's share menu. In **Send to**, choose **New session** or a chat. The chats show in the groups of the web UI's [session picker](/docs/serve/#add-to-a-session), and the chat you shared to last on that server comes first under **Suggested**. Type in **Search sessions** to find older and archived chats too. The shared text and supported files go into the draft for you to review before sending.

A link such as `caudra://new?prompt=Review%20the%20tests` opens **New session** with a draft for the chat you start. To open an existing chat on a particular paired server, use `caudra://n/<node>/s/<session>?server=<server-id>`. Add `&prompt=<encoded-text>` to fill its composer. Links never send the draft. Touch and hold the Caudra launcher icon for **New session** and up to three recent chats on the selected server.

### Offline sending and saved chats

If you send while disconnected, the message waits above the composer. **Edit** puts it back in the composer and **Cancel** removes it. When the chat reconnects, waiting messages go out in order. A retry does not start a second turn. On an older server, a message that may have gone out before the connection dropped waits for you to **Resend** or **Cancel** it.

Until the server answers, the app shows a dated copy of the session list and up to five recent chats. The outbox and saved chats stay in private files for each server. Android backup excludes them. Forgetting a server erases its files, including messages still waiting to go out. The app also erases them when the server signs the phone out.

### Export diagnostics

**Export diagnostics** in **Settings** builds a short report and opens the share sheet, where you choose the app that receives it. The app never uploads the report itself.

The report lists the app version, build, and variant, and the Android or iOS version. For each paired server it lists the server version, the features the server offers, the connection state, and how the last check of each address kind went (direct, Tailscale, or `caudra connect`). It also lists the push service kind, the registration status and last error, when the server last accepted a test notification, the notification permission, the number of live cards, and how many messages wait in the outbox.

The report leaves out prompts, session titles and IDs, tokens, pairing keys, addresses, host and node names, file paths, and credential names. It calls the servers server 1, server 2, and so on, in the order of **Paired servers**.

## Push notifications (experimental)

Push is off by default, and a server on Windows cannot send it. Set `push` under `[experimental]` in the server's global `caudra.toml`, then restart `caudra serve`:

```toml
[experimental]
serve = true
push = true
```

When you pair a server that has push on, the app asks **Get session notifications?**. **Continue** subscribes the phone for that server, and **Not now** leaves it off. **Notifications** in the app's settings turns it on or off for each server later.

The server sends a notification when a session it runs, or a session of a [linked process](/docs/serve/#linked-processes-experimental):

- Asks for permission
- Asks for a secret, such as an API token
- Waits for your answer
- Has a plan ready for review
- Waits for you in the [built-in browser](/docs/serve/#co-drive-a-run)
- Finishes its turn
- Stops with an error

With [agent messaging](/docs/messaging/) on, the server also sends one when something new waits in the hub's [inbox](/docs/messaging/#the-inbox-in-the-web-ui) for your review, such as a held message, a commission to approve, or group work that content screening paused. It names the agent or group, or how many items wait, and never the text. Tapping it opens the app's [inbox](#inbox).

When a turn ends while subagents or shell commands still run in the background, the finished notification waits until the last of them ends. If a new turn starts first, that turn's own end sends it. If a linked session goes offline while the notification waits, the server keeps it for up to 15 minutes.

Tap a session alert to open the chat. The server skips session alerts while the app is connected, except when a session you follow finishes or fails. You can receive that alert as soon as you put the app in the background.

The public Android lock screen alert shows the session title, or **Caudra session** if there is none, and a generic message. A summary shows only counts. After you unlock, the app can use the first line of the prompt to name an untitled session. Expand the alert to see the command or question.

On Android 11 and later, with a screen lock and a verified HTTPS address for the paired server, you can deny a call, allow it once if the full operation and target fit, or pick from up to three answers. Android asks for your screen lock before sending. A notification shows one line, so it never allows a call whose command or input holds a line break or a tab. Tap the alert to open the chat for more choices, longer calls or sessions on linked machines, and [approve the call](#approve-a-call) there.

A device gets at most 6 permission requests, questions, and plans a minute, and at most 4 finished turns, errors, and summaries. The two counts are separate, so finished turns never hold back a request. When the push service answers that it is busy or failing, the server tries up to 4 times, waiting 5, 10, and then 20 seconds between tries, or as long as the push service asks, up to 1 hour. The push service keeps an undelivered alert for 1 day. A newer alert for the same session replaces one the phone has not received yet. The Android app [fetches the alerts it missed](#missed-alerts-on-android) from the server.

**Devices** shows which push service a phone uses, such as `Notifications through ntfy.sh`. Signing a phone out deletes its subscription. When the push service answers that the subscription is gone, the server deletes it too.

### Missed alerts on Android

A phone that is offline for hours can miss alerts, for example when the push service drops them or a newer alert replaces them before they arrive. The server keeps the last 64 alerts it sent each phone for 1 day. It keeps them in memory, so restarting `caudra serve` clears them.

The Android app asks each server with notifications on for the alerts it missed:

- 5 seconds after any notification arrives
- Every 15 minutes while the phone has a network connection

It shows each missed alert once, oldest first. It skips a permission request or question that was answered in the meantime, and closes its alert if the shade still shows it. Opening the app marks the server's alerts as seen without showing them, because the home screen lists every session that waits for you.

The app asks in the background only with a verified HTTPS address for the server, the same address the answer buttons on notifications need. For a server that the app reaches only over HTTP, missed alerts stay missed, and the home screen shows the sessions that wait for you when you open the app.

In the notification shade, each session has one alert for its latest permission request, question, or plan. A newer one replaces it, and a finished turn or error closes it. Finished turns and errors stack, up to the 3 newest per session. The app drops an alert that arrives twice, and never shows an older request in place of a newer one.

To see what reached the phone, run `adb logcat -s CaudraPush`. The app logs each alert with its number, its age in seconds, and whether it showed it, and each catch-up with how many alerts it found.

### Snooze, mute, and quiet hours

To silence one session, tap **Controls** in its chat's header, then **Notifications**. Snooze its alerts for 1 hour or until 8:00 the next morning, or mute them until you turn them back on. Each change offers **Undo**. A snoozed or muted session sends no alerts, including permission requests and questions. It stays on the home screen with a muted bell icon. Alerts held back during a snooze or mute are not sent when it ends, but a session that waits for you still shows under **Needs you**.

In **Settings**, choose **Quiet hours and finished turns** in a server's **⋮** menu to set **Quiet hours**, such as 22:00 to 07:00. During quiet hours, only permission requests, questions, and plans ready for review come through. Finished turns and errors wait, and arrive as one summary alert when quiet hours end. Quiet hours follow the phone's time zone. When you travel, the app moves them to the new zone the next time it connects.

**Finished turns** picks how the phone shows a session that finishes its turn:

- **With sound** alerts like any other notification.
- **Silently** puts the alert in the notification shade without sound or a banner. On Android, it uses the **Quiet session updates** channel. The iOS app does not offer it yet.
- **In one summary** collects every turn that finishes in the 15 minutes after the first, then sends one alert such as **3 sessions finished**. Tap it to open the home screen.

Outside quiet hours, an error alerts with sound whichever you pick. The server skips a summary while the app is open, and forgets the turns it collected for one when it restarts. Each device keeps its own settings on the server, and signing the phone out deletes them at once.

### Live progress on Android

With notifications on, a turn you start on the phone gets a progress card that updates even after you close the app. It shows the session state, running subagent and shell counts, and the todo list as steps when the agent keeps one, such as **Step 2 of 5** with that step's text. On Android 16, a list of up to 10 todos gets one bar segment per step. Sessions open in a terminal show the same progress. Tap **Follow** in another session's header to show its card. **Unpin** in the header or on the card stops updates, as does swiping the card away. Otherwise the card closes when the turn and its background work finish.

In **Settings**, under **Live progress**, turn off **Show progress of messages sent from this phone** to follow only the sessions you choose. **Counts only** hides todo text on the card. On Android 16, Android can promote the card to a Live Update with a status bar chip. If promotion is blocked, tap **Open live update settings** to allow it. Earlier versions show an ongoing notification.

### Push services on Android

The Android app receives notifications through Google or through a [UnifiedPush](https://unifiedpush.org/) distributor installed on the phone, such as [ntfy](https://ntfy.sh/), Sunup, or NextPush. Google push delivers through Firebase Cloud Messaging, and the app offers it only when Google Play services is installed and enabled. A build made without Google push offers only distributors.

**Push service** in the app's settings lists the services this phone offers. When the app registers, it uses:

1. The service you chose, while the phone still offers it.
2. Otherwise the only installed distributor.
3. With several distributors, the one you pick when the app asks.
4. Google, when no distributor is installed.

On a phone with none of these, the app says that notifications are unavailable. Choosing another service registers the phone again with each server that has notifications on. When the chosen distributor is uninstalled, the app picks again in the same order. Some distributors, ntfy among them, need Android's battery optimization turned off to deliver while the phone sleeps.

### Check notifications

On Android, tap **Check notifications** under a paired server. The check tests each step between the server and the phone, then sends a test notification and waits up to 60 seconds for it to arrive:

| Step | Passes when |
|---|---|
| Notification permission | Caudra may post notifications. |
| Session alerts | The **Sessions** notification category is on. |
| Push service | A service is selected and installed. For Google, Google Play services is enabled. |
| Background delivery | Android lets the distributor run in the background. This step only warns, and Google skips it. |
| Phone registration | The phone holds a subscription from the push service. |
| Server subscription | The server holds that same subscription. |
| Test notification | The test arrives, and the step shows how long it took. |
| Missed alerts | The server keeps the alerts this phone misses, and the app can fetch them in the background. Without an HTTPS address for the server, this step only warns. |

An older `caudra serve` cannot report the subscription it holds, mark its test, or keep missed alerts. The check skips those steps and only sends the test.

With Google, **Phone registration** fails while Google Play services has not answered. When Google Play services refuses to register the phone, the step shows its error code, such as `PHONE_REGISTRATION_ERROR`.

A failed step offers a fix, such as **Open notification settings** or **Register again**, and the check skips the steps after it. **Run again** repeats the check. The test also shows as an alert in the notification shade.

On iOS, tap **Send test notification** under a paired server. **Last accepted** shows when the push service accepted the test, and the phone should show the alert shortly.

### What the push service sees

The server sends each notification as [Web Push](https://www.rfc-editor.org/rfc/rfc8030), encrypted for the phone with a key that only the app holds ([RFC 8291](https://www.rfc-editor.org/rfc/rfc8291)). The session name, alert text, and link travel inside the encrypted part. Depending on the alert, it can also contain the command (up to 180 characters) and its target, the question and its options, or the first line of the reply and change counts. The push service and the distributor see:

- The phone's subscription address, which identifies the app on that phone
- When each notification is sent, and its size
- The `Topic` header, a hash that lets a newer push replace an undelivered one. Live progress uses a different topic from alerts for the same session
- Delivery headers such as `Urgency` and `TTL`, which says how long the service can keep the message
- The server's public signing key and `https://caudra.ai` as the contact, which [VAPID](https://www.rfc-editor.org/rfc/rfc8292) requires

Frequent live updates reveal when work happens, even though the service sees only ciphertext for the session state and todo text. **Counts only** changes what the phone displays, not what the push service sees.

The signing key lives in `serve/push/vapid.pk8` in the [state directory](/docs/configuration/#directory-layout), readable only by your user.

### Self-hosted push services

The server sends notifications only over HTTPS, and only to public addresses, so a signed-in device cannot point the server at a machine on your network. To use a ntfy server on your LAN or tailnet, allow private addresses in the global `caudra.toml`:

```toml
[push]
allow_private_endpoints = true
```

Loopback and link-local addresses stay refused. Only the global `caudra.toml` may set `[push]`, and a project file that sets it fails to load with an error that says so.
