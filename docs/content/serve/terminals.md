---
title: "Terminals"
description: "Terminals that Caudra Serve runs on its machine and shows in center tabs."
---

Caudra Serve runs terminals on the server's machine and shows each one in a [center tab](/docs/serve/web-ui/#center-tabs) of the page. A terminal you hide keeps running, and its tab keeps up with it.

## Open a terminal

Choose `New terminal` in the `New tab` menu to open a terminal on the selected machine.

| Selection | Starting directory |
| --- | --- |
| Project or worktree | Its directory |
| No project | The open session's directory |
| Neither | `New terminal in…` lists worktrees and projects outside Git on every machine. |

- A terminal's tab goes in the layout of the sidebar row picked when the terminal opened.
- A terminal that no layout shows, such as one another device opened, gets a tab while a row that lists its directory, or `All projects`, is picked.
- Closing a terminal removes it from every layout.
- One server runs at most 32 terminals.
- A terminal holds the worktree it started in until you close it, even after its shell exits, so that worktree is not [removed](/docs/serve/projects/) meanwhile.

## Shell and environment

A terminal runs as the same user as the server, with that user's shell and the server's environment.

| Platform | Shell |
| --- | --- |
| Linux, macOS, other Unix | `$SHELL` if set, else the user's default login shell |
| Windows | `%COMSPEC%`, else `cmd.exe` |

Caudra adds these variables:

| Variable | Value |
| --- | --- |
| `TERM` | `xterm-256color` |
| `COLORTERM` | `truecolor` |
| `CAUDRA_WEB_TERMINAL` | `1` |
| `CAUDRA_WEB_TERMINAL_TOKEN` | the token that [`caudra open`](#open-files-from-a-terminal) sends |
| `CAUDRA_NAMESPACE` | the server's [namespace](/docs/configuration/#directory-layout), the one it was started with or else its default, so `caudra` in a terminal uses the server's config and finds the sessions the server shows |

Caudra removes settings tied to the terminal or editor that started the server:

- variables such as `TMUX`, `ZELLIJ`, `TERM_PROGRAM`, `WT_SESSION`, and `NVIM`
- every variable whose name starts with `HERDR_`, `ORCA_`, `WEZTERM_`, `ITERM_`, or `GHOSTTY_`, Orca's tokens among them
- the agent directories Orca sets in its own terminals, such as `OPENCODE_CONFIG_DIR` and `CODEX_HOME`, when they hold the directory Orca recorded
- `GIT_ASKPASS` and `GIT_EDITOR` when they point at VS Code's helpers

Your own settings stay, such as `ZELLIJ_CONFIG_DIR`, `WEZTERM_CONFIG_FILE`, `HERDR_CONFIG_PATH`, and a `CODEX_HOME`, `GIT_ASKPASS`, or `GIT_EDITOR` of your own. The directories Caudra keeps its state in stay too, Orca's included. On Windows, these names match in any letter case.

## What programs can do in a terminal

A program in a terminal can change its tab, reach the browser, and mark its prompts with escape sequences. The terminal follows the page theme, and programs can ask whether it is dark or light and request updates when it changes.

| Sequence | Effect |
| --- | --- |
| OSC 0, OSC 2 | The title names the tab. |
| `OSC 9;4` | Progress shows on the tab as a percentage, or as a spinner when the program does not know how far it got. |
| Bell, OSC 9, OSC 99, OSC 777 | A dot shows on a tab you cannot see, until you show it. With `Notify me when terminals ring` chosen in a terminal tab's menu and notifications allowed, the browser also shows a notification, at most one every 5 seconds for each terminal. |
| OSC 52 | The text goes to the browser's clipboard while the page has focus, up to 1 MiB, over plain HTTP too. The page says how many characters or lines the program copied. A program cannot read the clipboard. |
| OSC 7 | The shell's directory. `New terminal here` in the tab's menu opens there, else in the directory the terminal started in. |
| OSC 133 | Prompt marks. `Mod+Shift+ArrowUp` and `Mod+Shift+ArrowDown` scroll to the prompt before or after the top of the screen. |
| OSC 8 | `http:` and `https:` links open in a new browser tab. A plain click on a `file:` link [opens the file](#open-files-from-a-terminal). Other schemes do nothing. |
| OSC 1337 `File=`, sixel | Pictures, as iTerm2 inline images and `img2sixel` print them. |

Drop files or folders on a terminal to upload them to the directory `New terminal here` uses.

- The directory must belong to a listed project.
- A progress card shows the upload. Caudra asks before replacing files.
- The terminal inserts the uploaded paths at the prompt, quoted as needed.

### Pictures in a terminal

A terminal shows the pictures a program draws with iTerm2 inline images or sixel. Caudra's TUI reads `CAUDRA_WEB_TERMINAL=1` and draws images in full resolution rather than in blocks of color.

- The page keeps up to 16 MB of decoded pictures for each terminal and drops the oldest past that.
- Text a program writes over a picture's cells erases that part of the picture.
- A picture leaves the cursor on its last row, in the column where the picture started, and scrolls the screen when it reaches past the bottom.
- With each resize the page sends the server its screen size in pixels, which a program reads with `TIOCGWINSZ`.

## Focus, reloads, and reconnects

Switching to a terminal's tab puts the keyboard in the terminal. Coming back to the browser window or tab while a terminal shows does the same, unless you were typing in another field or a dialog is open.

| Event | What you see |
| --- | --- |
| Reload or open the server in another browser tab | The last 2 MiB of output, with alternate screen, mouse reporting, and bracketed paste restored as set. Clipboard writes, bells, notifications, and query responses do not repeat. |
| Connection lost | The terminal reconnects and resumes where it left off. |
| Output falls more than 2 MiB behind | The latest 2 MiB replace older output. Partial pictures never appear as text. |
| Login shell exits, as after `Ctrl+D` or `exit` | The terminal closes, and its tab closes in every browser and in the phone app. |
| Command exits, such as `caudra --session <id>` | The tab says `Exited` and keeps the last screen until you close it. |
| Click `×` | The terminal closes and its programs [stop](#close-and-keep-terminals). |

## Terminals on a touch screen

On a touch screen, a terminal has the [phone app's keys](/docs/mobile/#terminals) under it.

- Two rows hold `Esc`, `Tab`, `Ctrl`, `Alt`, the arrows, and more. A swipe up on a key sends its second label, and holding a key repeats it or locks it.
- Beside the keys are the paste, `Enter`, `Compose`, and keyboard buttons. The keys leave the on-screen keyboard as it was, and the keyboard button shows or hides it. `Compose` keeps its text only while the page is open.
- The on-screen keyboard moves to the terminal only if it is already open. Otherwise, tap the terminal or the keyboard button.
- Drag a finger up or down the terminal to scroll back through its output, and flick it to keep scrolling, unless your device asks for reduced motion. In a program that takes the mouse or uses the alternate screen, such as vim, less, or Caudra's TUI, the drag turns the program's mouse wheel instead.
- Pinch the terminal to make its text bigger or smaller, from 8 to 32 pixels. The shell gets the new number of rows and columns, and every terminal in this browser keeps the size.

## Copy, paste, and slow connections

Copying and pasting in a terminal uses the browser's clipboard, and the keys depend on the platform.

| Action | Windows and Linux | macOS |
| --- | --- | --- |
| Copy | Select text with the mouse | Select text with the mouse |
| Paste | `Ctrl+V` or `Ctrl+Shift+V` | `Cmd+V` |
| Send `Ctrl+V` to the program | `Ctrl` under the terminal, then `v`, on a touch screen | `Ctrl+V` |
| Select in a program that takes mouse clicks | Drag with `Shift` held | Drag with `Option` held |
| Menu in a program that takes mouse clicks | `Shift` and right-click | `Option` and right-click |

`Ctrl+C` always reaches the program. Right-click a terminal for a menu with `Copy`, `Paste`, `Select all`, and the terminal tab's own items. In a program that takes mouse clicks, such as Caudra's TUI or vim, a plain right-click goes to the program.

On a touch screen, touch and hold a word to select it, and drag the handles to change the selection. A touch selection copies only from `Copy`. The bar beside the selection has `Copy`, `Paste`, `Select all`, and `Open` or `Open file` when the selection is a link or a file. In a program that takes mouse clicks, such as Caudra's TUI, touch and hold and then drag to select in that program, which copies through OSC 52.

`Paste` in the menu or the bar reads the clipboard, which a browser allows only over HTTPS or on this machine's loopback address. Elsewhere, `Paste` opens a field under the terminal. Paste into the field with the key, or touch and hold it and choose `Paste`, and the text goes to the terminal. `Escape` closes the field.

### Local echo

Local echo shows printable ASCII at the end of a line and `Backspace` before the shell responds.

- An underline marks predictions on a slow connection or when the echo is late. The shell's actual output replaces them.
- Other input, such as `Enter`, an arrow key, or a paste, suspends predictions until the shell echoes your typing again.
- Passwords and keys that programs such as `vim` handle themselves stay hidden from local echo.

Choose `Local echo` in a terminal tab's menu to set it for all terminals in this browser.

| Choice | Predictions |
| --- | --- |
| `On slow connections` (default) | Predict only on slow connections. Skip the alternate screen and commands running in a shell that marks prompts with OSC 133. |
| `Always` | Show on any connection, also while a command runs or a program uses the alternate screen. |
| `Never` | Off. |

### Screen updates

`Screen updates` in a terminal tab's menu controls how every terminal in this browser handles fast output. The tab says `sync` when it shows the latest screen.

Scrollback keeps rows that scroll off between updates. If they exceed two screens, `[N lines skipped]` counts the rows omitted before the newest two screens.

| Choice | Output |
| --- | --- |
| `Every byte` | All the output. |
| `On slow connections` (default) | Switch to the latest screen when the connection is slow or the page falls behind. Return to every byte when the connection recovers. |
| `Latest screen` | Always the latest screen. |

## Open a session in a terminal

`Open in terminal` opens a session in Caudra's TUI, in a new terminal in the session's directory. The item is in a chat tab's right-click menu and in the `Session menu` below the prompt.

- The terminal runs the Caudra at the path the server started from, with `--session <id>`, rather than whichever `caudra` comes first on your `PATH`, so the TUI reads the server's sessions.
- After you upgrade Caudra, restart the server so its terminals run the same version as the server. When nothing is left at that path, the terminal does not open, and the error asks you to restart the server.
- The terminal replaces the chat tab in the same pane once the chat releases the session.

`Open in terminal` is greyed out:

- while a turn runs, while the session loads, and while the chat reconnects to the server
- after the server closed the session so its worktree could be removed, until you reopen the session
- while another process holds the session open, until you quit it there
- always on a server started with `--ephemeral`, because that server keeps its sessions only while it runs and Caudra in a terminal does not find them

## Close and keep terminals

Closing a terminal stops its shell and the programs attached to it.

| Platform | What happens |
| --- | --- |
| Unix, including Linux and macOS | All processes in the terminal session end, including background jobs. Programs with their own session, such as those started with `setsid`, keep running without delaying the close. Their output disappears. |
| Windows | Programs attached to the shell's console end with the shell. |

### Terminals that outlive the server

On Linux and macOS, how you stop `caudra serve` or `caudra node` determines whether terminals keep running.

```mermaid
flowchart TD
  A{How did you stop?} -->|Restart or other stop| K[Keep terminals]
  A -->|Ctrl+C, q, or uninstall| C{Foreground terminal available?}
  C -->|yes| Q{Keep terminals running?}
  Q -->|default| K
  Q -->|no| X[Close terminals]
  C -->|no| X
```

- `Ctrl+C`, `q`, `caudra serve uninstall`, and `caudra node uninstall` ask `Keep 2 terminals running? [Y/n]` in a foreground terminal. The count includes only running shells. `Enter` keeps them. Without a terminal to ask in, Caudra closes them.
- If another server takes over while the question is open, your answer closes nothing.
- Terminals survive a [restart](/docs/serve/#restarting), `caudra serve --replace`, `SIGTERM`, `SIGHUP`, [`POST /api/shutdown`](/docs/serve/api/), a crash, or `kill -9` without a prompt.

The next server using the same [state directory](/docs/configuration/#directory-layout) reconnects each terminal under its original id and accepts input again. It restores the screen and modes as on [reload](#focus-reloads-and-reconnects). New terminals never reuse an id.

Exceptions and limits:

- Under systemd, terminals survive a [login service](/docs/serve/#start-at-login) restart or stop unless `systemd-run` is missing or fails. The server logs a warning in that case.
- If a command exits while the server is down, restart the server within 24 hours to see its `Exited` tab. A login shell that exits closes once the server is back. Requests to [open files](#open-files-from-a-terminal) while the server is down do not carry over.
- If Caudra cannot start a terminal holder, the terminal ends with the server. If Caudra cannot connect to a new holder, the terminal never opens.
- Only one server or node at a time can keep terminals running per state directory. A second `caudra node` logs a warning and its terminals end when it stops.
- On Windows, stopping the server closes every terminal.

## The terminal socket

A terminal client connects to `GET /api/n/self/terminals/<id>/connect` over WebSocket.

1. Request a single-use ticket for that terminal from `POST /api/n/self/terminals/<id>/ticket`.
2. Within 60 seconds, offer `caudra.ticket.<ticket>` alongside `caudra.terminal` as subprotocols, as for the [chat](/docs/serve/chat/) socket.
3. Send a [hello](#hello). Each binary message starts with a byte that identifies its type.

| First byte | Message |
| --- | --- |
| `0x00` | A JSON control message |
| `0x01` | Output from the server, or input from the page |
| `0x02` | A `sync` frame, or its last part |
| `0x03` | A part of a `sync` frame before its last |

### Hello

The page's first message is a hello such as `{"hello": {"client": "<page id>", "seq": 12, "cursor": 4096, "mode": "raw"}}`. A socket that starts with anything else closes with `1003`.

| Field | Meaning |
| --- | --- |
| `client` | Names the page, with the same id on every socket it opens to the terminal. At most 64 bytes. |
| `seq` | The number of the first input the socket carries. Each input after it counts one more. |
| `cursor` | The offset into the terminal's output to replay from, or `-1` for output from now on. A `sync` socket ignores it. |
| `mode` | `raw` for the terminal's output byte for byte, or `sync` for frames of its screen. |

### Control messages

The terminal server sends JSON control messages alongside output.

| Message | When |
| --- | --- |
| `{"cursor": 4096, "truncated": false, "unanswered": 0}` | Once the replay is sent. `cursor` is where live output starts. `unanswered` counts the bytes at the end of the replay that no page had received, whose queries this page answers. `truncated` says the server no longer had the output at the asked offset. |
| `{"inputAck": 12}` | Once the shell got input 12 and every input before it. |
| `{"echoAck": 12}` | The server has sent output covering the echo of input 12. In `sync` mode this follows the frame containing the echo. |
| `{"open": {"worktree": "…", "root": "…", "branch": "main", "loose": false, "path": "src/lib.rs", "line": 42, "column": 7}}` | When a program in the terminal [opens a file](#open-files-from-a-terminal), on the sockets of the pages that open it. `worktree` is the id the [workbench](/docs/serve/api/#workbench-api) reaches the file's worktree by, `path` is relative to `root`, and `loose` marks a file outside every listed project. |
| `{"openRefused": {"path": "…", "reason": "…"}}` | When a file did not open, with the reason. |
| `{"pong": 1234.5}` | In answer to the page's `{"ping": 1234.5}`. |

- A truncated replay restores terminal modes and skips incomplete escape sequences. The page clears its screen before replay.
- The page resends unacknowledged input after reconnecting. The server delivers each input once for the last 64 pages that typed in the terminal.
- If messages stop, the page shows how long ago it last heard from the server.

### Sync frames

A `sync` socket gets frames of the terminal's screen instead of output. A frame starts with `0x02`, its number in 4 bytes, and the output offset it shows up to in 8 bytes, both big-endian. The rest turns what the page shows into the screen.

- A frame that does not fit in one 64 KiB message comes in parts with the same header. Each part but the last starts with `0x03`, and the page draws the frame once its `0x02` part came.
- The first frame and the first after a resize contain the whole screen. Later frames carry scrollback and changed rows, subject to the [scrollback limit](#screen-updates).
- Frames also carry titles, notifications, clipboard writes, prompt marks, colors, bells, and queries. The first frame can include unanswered queries.
- Pictures do not scroll the screen. Oversized or unsupported pictures do not appear. After a full frame, pictures reappear when the program redraws them.
- Send `{"ack": 3}` after drawing frame 3. The server allows at most 2 unacknowledged frames.

### Input, resize, and close

The page sends input as `0x01` messages and resizes a terminal with `PUT /api/n/self/terminals/<id>`.

- Each input message is at most 64 KiB with its tag. A larger one closes the socket with `1009`. The page splits a paste into messages that fit.
- Input typed while the page has no socket waits for the next socket, up to 64 KiB and for a minute. Past that the page drops it and says so on the screen.
- When the shell exits, the socket closes with `4404` after the last output.
- A page that reads output more slowly than the terminal writes it, so that the 2 MiB the server keeps no longer hold what the page has not read, is closed with `4408` and reconnects from its cursor.

## Open files from a terminal

`caudra open` in a terminal opens a file as a tab of the page, as VS Code's `code` command does. `caudra open src/lib.rs:42:7` opens `src/lib.rs` at line 42, column 7.

- Without a position, the file opens at the top.
- Each path is relative to the working directory, and `caudra open` takes several.
- A file whose own name ends in `:12` opens as itself rather than at line 12.
- When a file does not exist or is not a file, `caudra open` says so and exits with code 1. Outside a terminal of the web UI it exits with code 1 too.
- In `tmux`, run `tmux set -g allow-passthrough on` so the server receives the open request.

The file opens in a persistent tab and takes focus. Caudra picks the first available pane:

1. The focused pane if it does not contain the terminal.
2. The pane you used before the terminal's pane.
3. The terminal's pane.

Only the page that last sent input opens the file. If that page is disconnected, every page currently showing the terminal opens it. Pages that connect later do not.

### Click a path in the output

Hold `Ctrl`, or `Cmd` on macOS, and a path in a terminal's output is underlined under the pointer. Click the path to open the file the same way `caudra open` does.

- A path can end in `:42`, `:42:7`, or `(42,7)`, as compilers print them.
- A path without a `/` counts only when it ends in an extension, such as `a.ts`.
- A relative path starts in the directory the shell last reported with OSC 7, else in the one the terminal started in.

### Files outside your projects

A file inside a listed [project or worktree](/docs/serve/projects/) opens in that worktree. A file outside every one opens only while the machine serves terminals, which a [`caudra node`](/docs/serve/nodes/) does while its [link limits](/docs/serve/nodes/#link-limits) serve `terminal`.

- The tab of such a file says `Outside your projects. Opened from a terminal, which can read any file you can.`
- `Add as project` adds the file's git repository, or its directory outside one, as a project.
- The server remembers the last 64 outside folders. After a server restart or once the machine stops serving terminals, the tab asks you to reopen the file from a terminal.
- When a file does not open, such as one that was deleted, the page shows why.
