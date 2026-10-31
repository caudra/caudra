---
title: "Web server"
description: "Start one Caudra web server per user with caudra serve (experimental)."
---

`caudra serve` starts your Caudra web server. It serves a small API and the [web UI](#web-ui).

The web server is experimental and off by default.

## Turn it on

Set `serve = true` under `[experimental]` in the global `caudra.toml`:

```toml
[experimental]
serve = true
```

Until then, `caudra serve` and `caudra serve pair` refuse to start and name the switch. Restart open TUIs after you turn it on, so that the server can show their [session status](#session-status) and [follow](#chat) their sessions. See [Experimental features](/docs/configuration/#experimental-features).

## Start the server

```bash
caudra serve
```

```text
Caudra server ready
http://127.0.0.1:22837/#code=Hk3…
```

Open the link within five minutes to sign in. The server runs until you press `Ctrl+C`, close its terminal, send it `SIGTERM` on Linux or macOS, or call [`POST /api/shutdown`](#api).

## One server per user

Each [state directory](/docs/configuration/#directory-layout) has at most one server. A lock file in it decides which process serves, and `serve.json` beside it tells clients where that server listens. On Linux and macOS the server also listens on a Unix socket, `serve/socket` in the same directory. Only your user may enter the `serve` directory, so no other user can connect to the socket. Run `caudra serve` again while a server runs and it prints a fresh sign-in link for that server and its process ID, then exits:

```text
Caudra server already running
http://127.0.0.1:22837/#code=Qm8…
PID 41234
```

It exits with code 0 when the running server is the same Caudra version. When the versions differ, it also prints both versions on stderr and exits with code 2. `caudra serve --replace` asks the running server to stop, waits for it to let go, and starts in its place.

A server that was killed leaves its `serve.json` and its socket behind. The next `caudra serve` finds the lock free, removes both, and starts. It removes only a socket that your user owns. When something else stands at `serve/socket`, or `serve` is not a directory that only your user may enter, `caudra serve` leaves it in place and exits with an error that names it. When the server that `serve.json` names does not answer, or refuses the secret in it, for example because it is stopping, `caudra serve` asks again for up to five seconds and starts once the lock is free. When a server answers with the right secret but is another process than the one `serve.json` names, `caudra serve` exits with an error that names both process IDs.

`caudra serve` trusts `serve.json` only when it is a regular file that your user owns and no other user may read or write. Otherwise it exits with an error that names the file. For a file of another user, the error tells you to remove it. For a file of yours that others may read or write, it gives the `chmod 600` that fixes it. Windows skips the owner and mode check, so there the file is as private as your user profile. The regular-file check runs everywhere.

On Linux and macOS, the state directory must belong to your user, and no other user may write to it, because whoever may write there could replace `serve.json` and the socket. Caudra creates it that way, and at startup makes it owner-only again when other users may write to it. When it belongs to another user, or its mode cannot be changed, `caudra serve` exits before it touches anything in it, with an error that names the directory. For a directory of another user, set `XDG_STATE_HOME` to a directory of your own. Otherwise the error gives the `chmod go-w` that fixes it.

A Unix socket's path has a length limit: 107 bytes on Linux and 103 on macOS. When the state directory is so deep that `serve/socket` in it is longer, `caudra serve` exits with an error that names the path and the limit. Set `XDG_STATE_HOME` to a shorter directory.

On Linux and macOS, `caudra serve` reaches the running server over the socket. It sends the secret only after it has checked that the process on the other end runs as your user, and browsers that hold every connection to the port cannot keep it out. On Windows it reaches the server over its port, and sends the secret only to a loopback address or one this machine has at that moment. After this machine loses the address the server listens on, it refuses with an error that says to start the server again. Each request waits up to two seconds for an answer, and `caudra serve` asks again for up to five seconds in all. While browsers or other programs hold every connection to the port, it can run out of time and exit with an error that the server did not answer. A held connection frees within 11 seconds, or within 12 minutes while it creates or removes a [worktree](#projects-and-worktrees), so run it again. If that server stops just as you run `caudra serve` and a program of another user takes the port at that moment, that program receives the old secret, which no longer works, and the sign-in link that `caudra serve` prints opens that program's page.

## Ports and addresses

| Build | Default port |
|---|---|
| Release | `22837` |
| Debug | `22838` |

A debug build also keeps its own state directory, so a debug server and a release server run side by side. `--port <PORT>` picks another port, and `--port 0` picks any free one. When the port is taken, `caudra serve` exits with an error that names the address. On Linux it also names the program that holds the port when that program runs as your user.

The server listens on `127.0.0.1`. `--bind` takes another IP address: another loopback address such as `::1`, one address of this machine such as its Tailscale address, or `0.0.0.0` or `::` for every address, so that [other devices](#another-device) reach it. `localhost` is refused with a pointer to `127.0.0.1` or `::1`, and other names are refused as invalid IP addresses. The API is plain HTTP, so on an address outside loopback the server prints a warning on stderr: anyone on the network between a device and the server can read and change what they send each other. Outside a network you trust, such as a tailnet, keep the server on loopback and reach it through `ssh -L` or a TLS proxy such as `tailscale serve`.

The server answers requests addressed to `localhost`, a loopback address (`127.0.0.0/8` or `[::1]`), the address it listens on, or a name or address that `allowed_hosts` in the global [`[serve]`](/docs/configuration/#serve) table lists, on any port. On `0.0.0.0` it answers the IPv4 addresses that this machine's network interfaces had when it started, and on `::` their IPv6 addresses too, since it then takes IPv4 connections as well. IPv4 link-local addresses (`169.254.0.0/16`) are among them, but IPv6 link-local ones (`fe80::/10`) are not, because a browser opens no link with one. On a system that lets `::` take IPv6 connections only, the server answers and lists only the IPv6 addresses. A request for any other name, such as a website whose name resolves to this machine, or with more than one `Host` header, gets `421 Misdirected Request`. Restart the server after an interface gets a new address. At most 256 connections to the port are open at once, and the socket has 8 of its own. A connection beyond them waits until one ends. A connection lasts at most 10 seconds, except while it creates or removes a [worktree](#projects-and-worktrees), which may hold it open for up to 12 minutes. The server then finishes the request in progress and closes the connection, or drops it one second later. This frees the connection of a client that sends a request slowly or never reads the replies, and a browser opens a new connection when it needs one.

## Signing in

The link carries a one-time sign-in code after `#code=`. A browser never sends that part of a link, so the code stays out of request lines and logs. The page trades the code for a device token, keeps the token in the browser's local storage for this address and port, and removes the code from the address bar. It does the same when you paste a link into a tab that already shows the page. Your browser's history may keep the link, but a code works once and only for five minutes. After that, run `caudra serve` again for a fresh link.

Each time a browser signs in, the server prints a line in its terminal that names the browser and the address it came from, such as `A browser signed in: Firefox on Android from 192.168.1.20:51432`. A line you did not cause means someone else used a link: open [Devices](#devices), select **Sign out every device**, and sign in again with a fresh link.

A browser stays signed in, across restarts of the server, until it goes unused for 30 days, 90 days pass since it signed in, or you [sign it out](#devices). Only requests count as use. An open page sends them, but an open chat or terminal socket or [status stream](#session-status) alone does not, and each closes when its browser's sign-in ends. The server sets no cookie, because a browser sends the cookies of a host to every port on it, including pages that other local servers serve.

Browsers keep site data, such as a service worker, per address. On a machine that other people log in to, a page another user served at your server's address before you can still run when you open it. Clear the browser's data for that address if someone else may have served there.

Scripts send the server's secret as a bearer token instead. Every start makes a new secret. `serve.json` holds it, and only your user can read the file. On Linux and macOS, send the request over the socket:

```bash
state=~/.local/state/caudra
secret=$(jq -r .secret "$state/serve.json")
curl --unix-socket "$state/serve/socket" -H "Authorization: Bearer $secret" http://localhost/api/info
```

The port takes the same request, as `http://127.0.0.1:22837/api/info`. Send exactly one space after `Bearer`.

A request without a credential, or with a wrong one, gets `401 Unauthorized`.

### Another device

To sign in a phone or another computer, start the server on an address that device reaches, then run `caudra serve pair` on the server's machine:

```bash
caudra serve --bind 0.0.0.0
caudra serve pair
```

```text
Open one of these links on the other device. A link signs in one device, once, within 5 minutes:
http://100.64.0.2:22837/#code=Vb2…
http://192.168.1.20:22837/#code=Vb2…
```

It asks the running server for a sign-in code, as a second `caudra serve` does, and prints a link with it for each address other devices reach the server at. The code works once, so only the first device that opens one of the links signs in. Run `caudra serve pair` again for the next device. When no server runs, it says so and exits with code 1. When the server listens on loopback only, or has no address another device can reach, it says so and how to restart it on another address, and exits with code 1.

A server started on an address beyond loopback prints the same lines when it starts, after its own link, so the first other device needs no `caudra serve pair`. Those links carry a code of their own, so signing in on the server's machine with its own link spends none of them:

```text
Caudra server ready
http://127.0.0.1:22837/#code=Hk3…
Open one of these links on the other device. A link signs in one device, once, within 5 minutes:
http://100.64.0.2:22837/#code=Vb2…
http://192.168.1.20:22837/#code=Vb2…
```

Through a TLS proxy, such as `tailscale serve`, open the proxy's address with the code from the link instead, such as `https://box.tailnet.ts.net/#code=Vb2…`, and list the proxy's name in `allowed_hosts` and its origin in `allowed_origins`, as [`[serve]`](/docs/configuration/#serve) shows.

### Devices

**Devices** in the sidebar lists the browsers signed in to the server, each with its browser and system, such as `Firefox on Android`, when it signed in, when it was last used, to the hour, and when it expires. The browser you use is marked **This device**. **Sign out** signs one browser out, and **Sign out every device** signs every browser out, this one too. A browser that is signed out gets `401 Unauthorized` on its next request, and its chat and terminal sockets and its status stream close at once. Its sessions and terminals keep running in the server. Signing every browser out also spends every sign-in link not yet opened, so it is what to do when a link reached someone it should not have.

The server keeps each browser's record in `serve/devices.json` in the [state directory](/docs/configuration/#directory-layout), across restarts. The record holds a hash of the browser's token rather than the token, so the file does not sign anyone in. Only your user may read the file. When it is a link, not a regular file of yours, or other users may read or write it, `caudra serve` exits with an error that names it. A browser that goes unused for 30 days, or signed in 90 days ago, is signed out then. The server keeps at most 64 browsers, and signing in one more signs out the one unused longest. When the server cannot write the file, a sign-in fails with an error that says so. A sign-out still takes effect at once, and its error says that the next sign-out or sign-in the server saves saves it too. Until then the server removes the file, so a restart signs every browser out rather than signing that one back in. When it cannot remove the file either, the sign-out holds only until the server restarts, and the server's terminal says so. Until a save succeeds, **Devices** in every other browser lists each such browser as **Signed out, not saved**, with a warning that says what a restart would do, sign every browser out or sign that one back in, and asks you to check that the state directory is writable. A **Retry** button saves them all. A browser that signed itself out this way shows the sign-in page, since it is signed out all the same.

## Web UI

The experimental web UI has a sidebar for projects and sessions, a central [chat](#chat), and a collapsible right panel. Drag the dividers to resize the sidebar and right panel. The page remembers the widths and selected panel for each session in this browser.

The right panel has **Files**, **Changes**, **Browser**, **Terminal**, and **Preview** tabs. **Files** and **Changes** open the [workbench](#files-and-changes-experimental). **Terminal** holds the [terminal tabs](#terminals). **Preview** opens [images, PDFs, and HTML pages](#media-and-html-previews-experimental). **Browser** opens the project's [built-in browser](#built-in-browser-experimental). Closing the right panel offers an **Undo** button.

Below 768 pixels wide, the page shows one panel at a time. The bottom bar switches between **Chat**, **Files**, **Changes**, **Browser**, and **Terminal**. The sidebar opens as a sheet. The composer follows the visible viewport when the keyboard opens, and the bottom bar leaves room for the phone's home indicator.

The **Theme** picker in the header selects **Light**, **Dark**, or **System**. The saved choice applies before the app loads. The UI uses system fonts and loads no fonts or scripts from another server.

Press `?` or select **Keyboard shortcuts** in the header to list the shortcuts. Mod means Command on Mac and Ctrl elsewhere.

| Shortcut | Action |
|---|---|
| `Ctrl+N` | Open the new-session form |
| `Mod+K` | Search sessions, messages, files, and actions |
| `Mod+Alt+ArrowDown` or `Mod+Alt+ArrowUp` | Open the next or previous loaded session |
| `Mod+B` | Toggle the sidebar |
| `Mod+Shift+B` | Toggle the right panel |
| `Mod+Z` | Undo the last change in this tab |
| `Alt+Shift+ArrowUp` or `Alt+Shift+ArrowDown` | Move the focused pinned session |
| `Mod+P` | Open a file picker |
| `Mod+Shift+F` | Search project files |
| `Mod+F` | Search the loaded conversation |

Search shortcuts work while typing. Other shortcuts leave text fields and editors alone. Terminals and open dialogs keep their keys. Undo in a text field, editor, or terminal belongs to that control.

The **Search everything** button opens the same palette as `Mod+K`. Its session results favor recent and frequent visits, recorded as layout data in this browser. **In messages** searches saved conversations across projects. **Files** searches names in the current worktree. Start a query with `>` to find an action. Arrow keys select a result and Enter opens it. On a phone, the palette fills the screen.

The page asks the server for `/api/info` every two seconds. When the server stops, a banner says that it is unreachable within a few seconds, and it clears once the server answers again. A restarted server keeps the browser signed in. When the browser was signed out, the page asks you to open a fresh sign-in link.

Every path outside `/api` and `/auth` loads the app, so a link such as `/sessions/<id>` opens it directly. The script and stylesheet files under `/assets/` carry a hash of their contents in their names, so browsers keep them for a year without asking again. The page itself is checked with the server on every load, so an upgraded server takes effect on the next reload. A missing file under `/assets/` gets `404 Not Found`, as does an unknown route under `/api` or `/auth`.

Session links also select a panel, such as `/sessions/<id>?panel=terminal`. `panel` accepts `files`, `changes`, `browser`, `terminal`, `preview`, or `chat` to close the panel. A file link uses `?panel=files&file=src/main.rs:42`, with a one-based line number. A diff link uses `?panel=changes&diff=src/main.rs`. A media link uses `?panel=preview&media=<sha256>`, with the stored file's 64-character lowercase hash. The Preview panel uses the conversation's media type when available, or asks the authenticated media endpoint with `HEAD`. Paths are relative to the session's worktree and must be URL-encoded when they contain reserved characters. `browser` reserves a selection for the later browser panel. Browser Back and Forward switch sessions without stopping their turns.

The page may load only the server's own scripts, styles, images, and fonts, and connect only to the server, including WebSockets to the same host and port. Inline scripts are blocked. The only inline styles allowed are the ones the page adds itself, such as the scroll lock while the sidebar is open on a narrow screen. Those carry a nonce that changes on every load.

## Media and HTML previews (experimental)

Click an image thumbnail to open a lightbox. Zoom with the controls, the mouse wheel, or a pinch, and drag a zoomed image to pan. The arrow keys and image buttons move between images in the session. On a phone, swipe an unzoomed image to move between them. **Download** saves the image. **Copy image** appears when the browser supports image clipboard writes. Escape closes the viewer and returns focus to its thumbnail.

Stored PDF attachments open in a PDF viewer with page navigation, text selection, document search, zoom, page thumbnails, and download. **Print current page** prints the page on screen. Large PDFs load byte ranges as needed and render only visible pages. The composer can [attach a PDF](#composer) to a prompt.

CSV and TSV files open as tables with a fixed header and a row count. The preview reads at most 2 MiB and shows up to 10,000 data rows and 128 columns. The toolbar says when a preview reaches a limit. A quoted field stays in one cell, even when it contains separators or newlines. Markdown files use the chat renderer, with highlighted code, math, and sanitized diagrams. Markdown previews also read at most 2 MiB.

SVG files open in an isolated, script-free viewer with zoom, reload, and download. Inline styles and embedded stylesheets keep their colors and layout. Scripts and external resources stay blocked. **Source** in Files shows the original text. Save SVG edits before previewing them. **Download** saves the original file. Audio and video play in place with seeking and download. Playback renews expired tickets and resumes at the same position. Downloads are limited to 64 MiB, or 8 MiB for worktree files. Playback streams files of any size.

Files and conversation media rows use the same viewers. Conversation rows include previewable files that an agent reads or writes. A file-backed row reads the current file in the session's worktree, so it shows the latest version rather than the version from when the agent read or wrote it.

HTML results run inline when their rows are near the viewport. Drag the frame's bottom-right corner to resize it. The toolbar reloads the page, shows its source, copies a link, or opens it in **Preview** or a new tab. Each frame load requests a fresh, single-use ticket. Scrolling far away unloads the frame. On a phone, **Tap to interact** gives the frame touch input, and **Scroll chat** returns it to the conversation. Viewers fill the screen on phones. Media that the session no longer references shows **No longer available**.

Render authors can follow the app's theme by listening for a message from `parent` with this shape:

```javascript
{
  type: "caudra:theme",
  version: 1,
  theme: "light", // or "dark"
  colors: {
    background: "…", foreground: "…", muted: "…", "muted-foreground": "…",
    primary: "…", "primary-foreground": "…", border: "…",
    accent: "…", "accent-foreground": "…"
  }
}
```

The app sends this message when the frame loads and when the theme changes. It contains only theme data. Check `event.source === parent`, `event.data.type === "caudra:theme"`, and `event.data.version === 1`. The color values are CSS colors. A render can set `--background`, `--foreground`, and the other named variables on its root element, then use them in its styles. The frame has an opaque origin, so the app posts the message with `"*"` as the target origin.

To fit its content, a render can call `parent.postMessage({type: "caudra:height", version: 1, height: 420}, "*")` on load and after content changes, for example from a `ResizeObserver` on its content wrapper. Send the content height in CSS pixels, without a minimum height based on the viewport. The app accepts only this exact shape, and only from that frame's window and opaque origin. It clamps finite positive heights to between 200 and 1200 pixels, and limits the displayed frame to 80% of the viewport height. A render that sends nothing stays at 360 pixels. Dragging the resize handle overrides automatic sizing until the frame reloads. The server injects no theme or resize script into a render.

The `render` module of the `code` tool publishes HTML for charts, diagrams, mockups, and wide tables. It requires `[experimental] serve = true` and a session open in the TUI or attached to an ACP client with `caudra/structuredOutput: 1`. The module becomes unavailable when no capable client remains. The TUI card shows the title, byte count, and a link to a local sandboxed preview.

The agent calls `await render.html(html, title=None)`. HTML is limited to 2 MiB. The result contains `media`, `url`, and `title`. `media.sha256` identifies the stored page, and `url` is `/api/media/<sha256>`. Pages allow scripts inside a sandbox without access to Caudra's origin or storage. HTTPS scripts, styles, and images can load from CDNs. Fetch, WebSocket, and form submissions are blocked. Do not include secrets in a page.

`GET /api/media/{sha256}` requires the same bearer token as other API requests. It serves only hashes referenced by current sessions in the server's state directory. Unknown or unreferenced hashes return `404`. Responses sniff the content type from bytes, use a safe inline filename, and carry a sandbox CSP and `X-Content-Type-Options: nosniff`. ETags support `If-None-Match`, and one byte range supports `Range` and `If-Range`. The direct endpoint disables scripts.

HTML previews use a separate document so the app keeps its strict CSP. An authenticated `POST /api/media/{sha256}/frame-ticket` returns `{url}` for a stored `HtmlRender` page. The client sets that relative URL as an iframe's `src` with `sandbox="allow-scripts"`, never `allow-same-origin`. The ticket expires after 30 seconds and works once. Reloading the frame requires a fresh ticket. The frame response enforces the sandbox and allows only same-origin ancestors. It cannot access the parent page's storage or make fetch requests. Do not use `srcdoc`, which inherits the app's stricter CSP and blocks preview scripts.

An `<audio>` or `<video>` element cannot send a bearer token, so playback uses a ticket in the URL. An authenticated `POST /api/media/{sha256}/play-ticket` returns `{url, expiresAt}`, where `url` is `/api/media/{sha256}/play?ticket=…` and `expiresAt` is 10 minutes after minting. Until then, the element can send that URL with every `GET` and `HEAD` request for that one item, `Range` requests included, so seeking works. Signing out the device that asked for the ticket ends the ticket and any reply still streaming. The reply has the sniffed `audio/*` or `video/*` type, `Cache-Control: private, no-store`, `Referrer-Policy: no-referrer`, and the sandbox CSP. Media of any other type gets `415 Unsupported Media Type`. The server logs a request's path without its query, so tickets stay out of its logs.

Stored SVG images have their own frame ticket, which applies their styles under a script-free policy. An authenticated `POST /api/media/{sha256}/svg-frame-ticket` returns `{url}` for media that sniffs as SVG, and `415` for anything else. Like an HTML frame ticket, it works once and expires after 30 seconds. The document's CSP is `sandbox; default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:`. Inline styles, `<style>` elements, and `data:` images and fonts apply. The policy blocks scripts and all network loads. Load the URL in an iframe with `sandbox=""`.

Worktree files have the same two tickets. `POST /api/worktrees/<id>/play-ticket` and `POST /api/worktrees/<id>/svg-frame-ticket` take `{"path": "…", "include_ignored": false}`. They return URLs under `/api/worktrees/<id>/play` and `/api/worktrees/<id>/svg-frame`, and each ticket opens only the path and `include_ignored` value it was minted for. Playback streams files of any size. An SVG frame reads at most 8 MiB.

Structured `Image` outputs use `source.sha256`. New generated `SavedImage` outputs use `media.sha256`, so the preview survives changes to the saved file. Older path-only outputs use the worktree read endpoint when `path` is inside that worktree. Prompt images use `content._meta.caudra.media.sha256` and leave `data` empty for structured clients. Other clients keep inline image data. PDF attachments appear in `_meta.caudra.documents`, with `stored.sha256` when their bytes are available. The browser fetches images with authorization headers and draws them on a canvas. The PDF viewer sends those headers on its range requests. Neither viewer needs a change to the app's CSP, and bearer tokens never appear in URLs.

## Chat

Choose a project and model in the main pane, then press **New session**. For a Git project, choose an existing worktree or **Create a new worktree**. A new worktree can use a named branch and a base branch. Leaving those choices empty generates a branch from the current `HEAD`. **Advanced directory** accepts an absolute directory on the server. The header's **New session** button opens the same form without leaving the current conversation. A worktree created successfully stays available if starting its session fails.

The session opens at `/sessions/<id>`, so a reload or a copy of the link in another tab opens the same session. The address names only the session. The page asks the server where it runs and loads it there, so a link cannot choose the directory. When the server does not list the session, the page asks you for the project directory.

The sidebar puts sessions awaiting an approval or answer in **Needs you**, followed by **Working**, **Pinned**, and **Recent**. A session appears in one section. A working pin moves back to **Pinned** when its turn ends. **Recent** groups sessions by project and worktree under collapsible headings. **Archived** starts collapsed and loads when opened. Lists load 100 sessions at a time, with **Show more** for the next page.

Above the sessions are the [projects](#projects-and-worktrees), with each repository's linked worktrees. Pick a worktree to list sessions in it and its subdirectories, including sessions opened through a symlink. Pick a project to list its main checkout and directories outside its worktrees. **All projects** lists them all. The list refreshes when the page reconnects, opens an unlisted session, or returns to focus. The sidebar search stays within the selected project. Each match shows the passage that matched, with the searched words marked.

A session row's action button or right-click menu offers pinning, renaming, archiving, forking, copying a link, and opening another tab. Drag a pinned row to reorder it, use its **Move pin up** and **Move pin down** actions, or focus it and press `Alt+Shift+ArrowUp` or `Alt+Shift+ArrowDown`. Pinning, reordering, archiving, and renaming offer **Undo**. `Mod+Z` undoes the latest change outside a text field, editor, terminal, or dialog. Undo history lasts until this page reloads. The pencil beside the conversation title also opens its rename field. A server without open-session rename support asks you to close the session first.

Each open session shows what it does under its name, as [Session status](#session-status) describes. A session that another process, such as a TUI, has open is marked **in terminal**. Opening it shows what that process has saved so far, read-only, under a banner that names the process ID. While a TUI runs a turn in it, the page streams its prompts, each once, and the reply, thinking, and tool cards with their output, as they come and in the order the TUI shows them, also in a page opened mid-turn. When the same TUI reconnects to the running server, the page keeps the text and cards it already showed. A compaction or revert replaces the conversation with its saved copy, without repeating the messages the compaction copied. A TUI started before the server finds it within a few seconds. A page already streaming 16 such sessions, or a server already streaming 64, shows a further one as it was saved when you opened it, with a note that it does not update. It takes no prompt. Quit it in the other process, and the banner says it is no longer open there, then press **Open here** to open it in the browser, or [take it over](#take-over-a-session) from the follow view. When a session fails to load, the page names the directory it tried to open it in.

- **Prompts.** Enter sends the prompt and Shift+Enter adds a line. The reply and the model's reasoning stream in as they arrive. Replies and tool output show as Markdown. HTML in them shows as text. Web and email links open in a new tab, and a link to anywhere else shows as plain text. A footnote mark jumps to its note in the same reply, and the note's arrow jumps back. An image in a reply shows as a link rather than loading. While a turn runs, choose **Queue** for a later turn or **Steer** to join the running turn. **Stop** cancels the turn and empties its queue for every tab. See [Composer](#composer).
- **Media.** Attached images and image tool results open from thumbnails. Stored PDF attachments open from document chips. `render.html` results show live sandboxed pages. Stored media can open in the **Preview** panel and remains available after a page reload while a session references it.
- **Tool calls.** Cards show structured results, live shell output, annotations, and decision summaries. Consecutive routine calls fold into work summaries, with failures marked. Write cards stay open by default. File changes offer unified and split diffs with word-level highlights. Read and search cards link to the selected file and line in the Files panel.
- **Approvals and questions.** In Ask mode, a tool that needs approval shows a card with what it would do: the command, the diff of a file edit or the whole content of a file write, the permission scopes each choice covers, any decision engine caution, and the tool's exact input. Below it is one button per choice, named as Caudra names it, such as allowing it once or rejecting it. Questions from the `question` tool and forms an MCP server asks for show as a form with a field per answer: text, a number, a checkbox, or a choice of one or several. The form checks required fields and numbers before it sends. When the same session is open in two tabs, both show the card, and answering in one clears it in the other.
- **Plan and subagents.** Plans and subagents appear in the timeline. A subagent card shows its progress, model, calls, duration, and report when the server supplies them. **Open transcript** expands its projected tool calls. **Cancel subagent** and **Stop task** stop active work. Workflow cards show phases and agent budgets.
- **Model and modes.** The pickers below the prompt switch the model, thinking effort, Build or Plan, and permissions. The model picker searches the server's catalog and puts **Favorites** first. Its stars are shared with the TUI and other clients. Thinking effort appears only for models that support it. Narrow panes collect these pickers under **Session settings**.

The server's permission flags apply to every session a browser opens or reloads. `caudra serve --yolo` starts each one in Full access and `--auto` in Auto, over the mode a session saved. Global `always_yolo` and `always_auto` set the default, as [Permissions](/docs/permissions/) describes. Anyone signed in to the server gets that mode.

The experimental timeline follows new output until you scroll away. **Jump to latest** shows how many new rows arrived while you were reading. Switching sessions restores their scroll positions within the tab. Long conversations render only nearby rows. On desktop, the turn numbers along the right edge jump to earlier prompts. `Mod+F` searches the loaded messages and tool titles. Enter moves to the next match, Shift+Enter moves back, and Escape closes search.

Prompts and replies render Markdown. Code blocks show syntax colors, a language label, **Copy**, and **Wrap**. Math renders locally with KaTeX, and Mermaid diagrams are sanitized before display. Large diagrams, custom diagram styles, and configuration directives stay as source. No renderer loads scripts or fonts from another server. Reasoning shows its newest lines in a bounded window, with duration when available. Expand **Reasoning** to read earlier text.

Large structured tool results load their first page when you expand the card. **Load next page** fetches more. The browser limits a deferred result to 32 MiB. Reported token usage and cost appear at turn boundaries, with a **Usage** summary in the session header. Message actions copy text and let you edit an earlier prompt. **Retry** on the last prompt requires a server that advertises retry support. **Fork from here** on a saved user prompt opens a new session with the conversation before that prompt, leaving the original unchanged. Guiding or replacing a subagent is not available from timeline controls.

Sessions run in the server, not in the page. Closing or reloading the tab does not stop a turn. When the page loses the server, it says it is reconnecting and tries again, waiting longer each time up to eight seconds. Once it is back, it loads every session it shows again, one after another, with the turn still running. A session whose worktree is still being removed loads once it has moved, and holds up none of the others meanwhile. Each session keeps showing what it showed until its new copy arrives. Until then, and when a session fails to load, you cannot send it a prompt, stop its turn, or change its model or modes, and what you type stays in the box. A reload tries a failed session again. When the server is still sending the page an earlier session, or is busy starting many other sessions, the session says `Catching up…` and the page tries again shortly. A new session the server is too busy to start opens once it can, and the page says why when the server stays busy. A reload does not bring back the rows of subagents that finished in an earlier turn; the transcript's card for each subagent still shows what it returned. Stopping the server ends the sessions' running turns.

When a session that was working opens again after the server stopped or crashed, its work picks back up as [Resuming after a restart](/docs/sessions/#resuming-after-a-restart) describes. The first page to open it shows a notice above the prompt box. The notice says what was cut off, the turn or how many tasks, and whether the tasks restarted. When Caudra picked the work back up, the notice is titled **Resumed after interruption** and says a cut-off turn continues with your next prompt. When it did not, as with `resume_interrupted = "off"` or work that stopped long ago, the notice is titled **Interrupted when Caudra stopped** and says your next prompt starts a new turn that is told what was cut off. The notice goes away once a turn starts in the session, wherever it was started, including one Caudra starts without a prompt, such as for a finished workflow or an automation. When that page reconnects and loads the session again, it shows the notice only while the interruption is still open, that is, while no turn has started since. Caudra tells only the first page, so another tab or device that opens the session later, or the same tab reloaded, shows no notice. When you [take over](#take-over-a-session) a session, the page that took it over is the one that shows the notice.

The page speaks the [Agent Client Protocol](/docs/acp/) to the server over a WebSocket at `GET /api/acp`, one JSON-RPC message per text message. A message that holds a line break closes the socket with `1007`, and one over 32 MiB, room for the largest image a prompt takes, with `1009`. Very large output is shortened for the browser, never in the session, and the page says what it does not show. Long text arrives in several pieces of the same message, so all of it shows, unless the pieces would take more than twice the text or more than the page has room for; then it is cut short instead. Tool output, a diff, or a long list, such as a plan, is cut short with a note of how much is not shown, and an image shows as a note in its place. A model, mode, or permissions picker whose list is cut short says how many more choices it held, below the ones it offers, and when whole settings are left out, a note beside the pickers says how many. A message that cannot be cut short enough shows as a note in its place. An approval too large for the browser shows as a short note that offers only its reject choices and **Dismiss**, and a question too large for it shows as a short note you can only skip, so you never approve or answer what you cannot see. **Reject exact call for project** on such a note denies that exact call in this project, as it does on a full card. When an open approval's details change, such as a new caution, its card shows the change, or turns into such a note when the browser can show the change only shortened. A message whose session, tool call, or address alone is too long for the browser does not reach it at all. A tool call left out this way shows as one note per turn that a tool call could not be shown, and when a turn or a subagent ends, any of its tool cards still running show **Interrupted**. An approval or a question that cannot reach the browser even as a short note is cancelled unless another client takes it. One asked while no page is open, or while every page just lost its socket, waits, and the next page that connects shows it. An answer that is too large, such as a page of the session list, comes back as an error. Should the socket still close with `1009`, the session that was loading says why and loads again only when you open it again. A browser cannot send an `Authorization` header on a WebSocket, so the page first trades its device token for a ticket with `POST /api/acp/ticket`. It offers the ticket as a second subprotocol, `caudra.ticket.<ticket>`, beside `caudra.acp`, so the ticket appears in no address, history entry, or log. A ticket works once and only for 30 seconds. The server answers with `caudra.acp` alone, so the ticket is not sent back.

The server opens a socket only for a page it served, as [API](#api) describes for every request that changes something. A socket from another origin gets `403 Forbidden` before its ticket is used. A request that is not a WebSocket handshake, or whose `Sec-WebSocket-Key` is not one 16-byte key, gets `400 Bad Request`, and one that asks for a WebSocket version other than 13 gets `426 Upgrade Required`. A socket without a fresh ticket gets `401 Unauthorized`. A socket does not count toward the 256 connections and is not bound by their 10-second lifetime. The server pings it every 15 seconds and closes it when the page has not answered for 45. At most 64 sockets are open at once, and one beyond them gets `503 Service Unavailable`. When the server closes a socket, it waits up to half a second for the page to close its side.

### Composer

The composer is part of the experimental web UI. It grows with the text and stays above the phone keyboard. Enter sends, Shift+Enter adds a line, and Escape closes a suggestion list. In an empty composer, ArrowUp recalls a prompt sent from this browser. ArrowUp and ArrowDown then move through that session's recent prompts. Editing the recalled text returns the arrow keys to normal.

Start with `/` to choose a command advertised by the session, including skills and MCP prompts. The list shows argument hints when the command supplies them. Type `@` to choose a listed session or a file inside the session's directory. A selected file becomes a chip and is sent as a resource link. The server reads the file as context when it accepts the prompt, and attaches a PDF to the prompt instead. Session mentions insert `@session:<id>` as a reference, not the session's transcript. File suggestions require a listed project and the server's quick-open endpoint.

Paste an image, drop it anywhere in the chat, or use **Attach images**. PNG, JPEG, WebP, and GIF are supported. Thumbnails show above the prompt, with a remove button on each chip. **Attach PDF**, PDF drops, and PDF pastes require a server that advertises PDF prompt support. Otherwise the PDF control is disabled with **Needs a newer server**. A model that cannot read PDFs gets a note naming each attached PDF instead. The server refuses a prompt whose PDFs have more pages than the model reads in one request. PDFs show as document chips. Each message takes up to eight attachments, with a combined limit of 5 MiB. HEIC and other file types are refused. A text paste of 32 KiB or more becomes a text attachment. The text still goes to the model as context. Messages have a 512 KiB text limit, including text attachments.

While a turn runs, **Queue** is the default. Switch to **Steer** beside the send button to send into the running turn. Ctrl+Enter or Cmd+Enter uses the opposite action. The queue lives on the server and survives a tab reload or close. Every tab attached to the session sees its changes. Queued prompts appear above the composer, where you can edit or remove them. Drag a prompt's handle to reorder it, use ArrowUp and ArrowDown while the handle has focus, or use its **Up** and **Down** buttons. Unsaved edits do not hold a prompt in the queue. If it starts before you save, the server refuses the edit. **Stop** empties the queue, and a failed turn also clears waiting prompts. `/compact` cannot be queued.

The model picker puts starred models in **Favorites** above the rest of the catalog. Select a star to add or remove a favorite without selecting the model. Changes from the TUI and other clients update the picker.

**Edit** on an earlier prompt asks before removing that prompt and everything after it from the conversation. Every attached tab sees the rewind. The returned text and attachments replace the current draft, and the composer receives focus. Files are not reverted. Editing is unavailable while a turn runs or a question waits for an answer. **Retry** reruns the last prompt when the server supports it. Otherwise it is disabled with **Needs a newer server**.

Text drafts and prompt history are saved per session in this browser's local storage. Unsent attachments stay in memory and are lost on reload. History keeps up to 40 prompts per session, with prompts longer than 32,768 characters kept only until reload. Local storage keeps up to 30 sessions within a 2 MiB text budget. Drafts and prompt history do not sync to other browsers or the TUI.

### Background work (experimental)

Open **Tasks** in the right panel, or in the bottom bar on a phone, to see the session's subagents and background commands. A child task appears under the task that started it. Rows show status, elapsed time, reports, and the latest activity and model when the server supplies them. Workflow runs that the server reports are listed above the tasks. Select a run to see its phases, agent budget, token usage, and logs.

Select a subagent to read its saved transcript and send guidance. **Send guidance**, or Enter in the field, queues your message for the next step. Shift+Enter adds a line. **Replace…** asks for confirmation, then ends the current turn and starts a new one with your message. Replacement and **Cancel subagent** do not undo work already done. A background command has **Stop task** instead. A finished task takes no guidance and cannot be cancelled. When the server refuses a request, its reason appears beside the controls.

The transcript is read-only and shows the messages the task has saved, up to 50 a page. It opens at the latest page. **Load earlier** adds the previous page above without moving the messages you are reading. While a task runs, its new messages appear each time it saves, and the view follows them if you are scrolled to the bottom. When the task ends, the transcript loads its final saved messages. On an older server, the transcript opens at its start, **Load later** moves to the next page, and task activity refreshes the open page. The list holds running tasks and the finished tasks the server still keeps, so older tasks of the session can be missing.

Subagent rows in the sidebar and **Open in Tasks** on chat cards open the same panel. A link such as `/sessions/<id>?panel=tasks&task=<task-id>` selects a task without replacing the main conversation. Reconnecting reloads the task list and transcript. When a TUI holds the session, the panel is read-only. On an older server, the panel names the controls that need a server update.

### Take over a session

On Linux and macOS, the banner of a session that a TUI holds offers **Take over** and **Take over now**. **Take over** asks the TUI to let go of the session once its current turn ends, together with any approval or question that turn waits on. **Take over now** asks you first, then has the TUI stop the turn at once, with the subagents it started. The TUI shows a notice, saves the session, and closes only that tab. When it was the last tab, a new session takes its place. The server then opens the session itself, so no other program can open it in between, and the page opens it for writing, with everything the TUI saved. When no page opens the session within a minute, for example because you closed the browser, the server closes it again, so a TUI can open it. Taking over a session the server already has open opens it at once, and one no other program holds opens in the page as **Open here** does. While a worktree removal is still moving the session, the take-over is refused, so take it over again once the removal ends. When the TUI exits while it lets go, the session is taken over all the same. The server asks only the process that holds the session, and only processes of your user can receive the request.

The TUI also keeps the session while its workbench has unsaved edits, and while it transfers files to or from a sandbox or changes its workspace, also when one of these starts while it saves the session. **Take over** waits for these to end, and **Take over now** is refused with the reason. The TUI has 10 seconds to let go. When it does not, for example because its turn runs longer or the process is stopped, the banner says that the TUI kept the session, and the session stays open in the TUI. A program other than the TUI, such as `caudra acp` or a headless run, cannot be asked, and the banner says to quit it there. On other platforms, such as Windows, the banner offers no take-over, so quit the session in the TUI and press **Open here**. When two browsers take over the same session at once, one opens it and the other says that another take-over is under way.

## Projects and worktrees

The server lists a project for every directory a saved session works in, and for every directory you add. A git repository is one project, named after its main checkout, wherever in it a session works. Its linked worktrees are listed under it, the main checkout first, each with its branch and the sessions that work in it. A bare repository is a project named after its own directory, with linked worktrees only. A submodule is the main checkout of a repository of its own, so its linked worktrees are listed under it. A directory outside git is a project of its own with no worktrees. Added projects stay listed after the server restarts. A worktree created or removed elsewhere, by `/worktree` or by git, shows up the next time the list loads.

In the sidebar, the button beside **Projects** adds a project by its absolute path and picks it. The button on a project or worktree row starts a new chat in its directory. Under a repository, **New worktree** asks for a branch and creates the worktree, then picks it and starts a chat there. The bin on a worktree row asks before it removes the worktree. When the server refuses, the row says why until you dismiss it.

A new worktree is made as [`/worktree`](/docs/worktrees/#creating-a-worktree) makes one outside Herdr and Orca: git creates a branch and a directory for it under `worktrees.directory`. Leave the branch empty to have one named for you, starting with `caudra/`. It starts at `HEAD` unless you name another branch, tag, or commit.

Removing a worktree keeps its branch, and its saved sessions move back to the same directory in the main checkout, or to the main checkout itself when it has no such directory, as a [removal](/docs/worktrees/#removing-a-worktree) by `/worktree` does. The sessions of a bare repository's worktree all move to the repository's own directory, never into a directory inside it. A server started with `--ephemeral` moves its own sessions and leaves your saved sessions where they are. A session counts for the worktree it works in even when it was opened through a symlink, or works in a directory deleted since. The server refuses the removal, and changes nothing, when:

- the worktree has uncommitted changes. The refusal names the first ten changed files and counts the rest. Commit, stash, or discard them first. Untracked files count even when the repository's git config hides them. Ignored files, such as `.env` or `node_modules`, do not count, and they are deleted with the worktree, as `/worktree` deletes them.
- a session that works in it is busy in the server: running a turn, waiting for your answer to a question or an approval, or starting. The server then closes none of its sessions there. A session open in another Caudra refuses the removal too. The refusal names the first ten such sessions and counts the rest. Let the turns finish, or close the sessions, first. A server started with `--ephemeral` also refuses while one of your saved sessions there is open.
- a session there does not close within 30 seconds. The server then says what each such session is doing, and the refusal names it, saved or not: by name alone when it is busy, followed by `still stopping` when it closed but has not stopped yet, or by `still open` when the server cannot say in time. Remove the worktree again once it has stopped.
- a terminal in the browser started in it, in a directory inside it, or through a symlink that leads into it, and is not closed yet, even when its shell exited. The refusal counts them. Close them first. Only the directory a terminal started in counts: a terminal that changed into the worktree with `cd` later does not hold it, and loses its directory when the worktree goes.
- the worktree is already being removed.
- the server is stopping. It creates no worktree then either.

The server's own sessions in the worktree that are idle close before it is removed. A page that shows one says `This chat closed so its worktree, <name>, could be removed.` Its prompt box takes nothing until you press **Reopen**, which opens the session from the directory it moved to. Clicking it in the sidebar does the same. When the removal is refused after they closed, because a file changed meanwhile or a session there is open in another Caudra, **Reopen** opens the session where it was. A session still stopping says so when you press **Reopen**, and opens where it was once it has stopped. One whose stop failed says why instead. A page that was disconnected while its chat closed, or whose chat failed to open, asks the server where the session works now when it connects again and when you click the chat in the sidebar. A chat in a remote workspace, which no removal moves, and a new chat the server has not saved yet open where they were.

While a removal runs, the server opens no session and starts no terminal in the worktree, even through a symlink to it, and a page that asks to gets an error saying why. A session another Caudra opens there meanwhile stays in the removed directory until that Caudra closes it, and moves out the next time the projects are listed after that. When the worktree is gone but its sessions could not be moved, the server says so, and listing the projects again moves them, even one opened through a symlink to the worktree, unless that symlink leads to a directory that exists by then.

The main checkout cannot be removed.

### Files and Changes (experimental)

The **Files** panel browses the current session's Git worktree, including a repository's main checkout. Folders load when expanded, single-folder chains share a row, and Git status letters mark changed files and their parent folders. **Show ignored** includes files hidden by ignore rules. The row menu opens with its action button or a right click. It can create a file or folder, rename an entry, copy its relative path, or delete a file or empty folder. Rename offers **Undo**. Delete asks first and cannot be undone.

Open a file to edit it in a tab. **Browse files** returns to the tree without closing tabs. A dot marks unsaved edits. **Save** or `Mod+S` writes the draft only if the file still matches the version you opened. An external change reloads a clean tab. A dirty tab keeps its draft and shows a banner. On a save conflict, **Reload** replaces your draft after confirmation, **Compare** shows disk contents against your draft, and **Overwrite** asks before saving against a fresh disk version. A concurrent change can still refuse the overwrite. Closing a dirty tab asks before dropping its edits. Unsaved tabs remain while switching panels and worktrees in this page, but are not saved to the server until you save the file.

The browser tab backs up unsaved drafts in session storage, so a reload or a switch between desktop and phone layouts can restore them. Closing the browser tab clears that backup. If browser storage refuses a backup, the panel warns you to save before reloading or changing the window layout.

Images, PDFs, CSV/TSV tables, SVG, and Markdown open in the same viewers as conversation media. Audio and video play in place with seeking and download. For text formats with a viewer, **Source** opens the file in the editor, and **Preview** returns to the viewer. Tables and Markdown show unsaved edits. SVG previews show the saved file with its styles. Markdown uses the chat renderer and does not execute HTML or load images. Other binary and non-UTF-8 files show their metadata instead of an editor. Binary files never open in the text editor. The server refuses reads above 8 MiB.

**Quick open** or `Mod+P` finds files by name. **Search** or `Mod+Shift+F` searches file contents with optional regex, case, whole-word, include-glob, and exclude-glob filters. Results arrive grouped by file. Select a match to open its line. Search reports when it reaches its result limit, and **Cancel search** stops a running search.

In Search, **Show replace** opens a replacement field with the same filters. **Preview replacements** shows before and after text grouped by file. Select whole files, then confirm **Replace in N files**. Regex replacements support `$1`, `${name}`, and `$$` for a literal dollar sign. A limited preview warns that every match in a selected file changes, including matches not shown. Files with unsaved edits start unchecked. Selecting one changes only its saved contents and keeps the draft with a conflict banner. Files changed since the preview are skipped, with an option to preview again. Results explain what happened to each file. Replacement has no undo. Use **Open Changes** to review the result.

The **Changes** panel groups **Staged**, **Changes**, and **Untracked** files under the branch name. Stage or unstage one file or a whole group. Staging reads disk contents, not unsaved editor drafts. Discard asks first, restores tracked files to their staged contents, and deletes untracked files. It cannot be undone. The commit box commits staged files with `Mod+Enter` or its button. Git hooks and signing settings apply. A rejected commit keeps the message and shows the command output. **Push branch** uses the configured upstream. **Pull branch** permits only fast-forward updates. Both show their output.

Select a changed file to open its diff. **Previous changed file** and **Next changed file** move through the groups. Desktop offers unified and split views. Phones use unified diffs and show one full-screen panel at a time. File rows and workbench action buttons have touch targets of at least 44 pixels.

### Workbench API (experimental)

Authenticated clients can browse and edit a checkout through `/api/worktrees/<id>/`. The main checkout uses its listed worktree ID too. The browser's Files and Changes panels use these endpoints.

`GET tree?path=` lists one directory, `GET read?path=` returns file bytes, and `GET quick-open?q=` ranks file paths. Reads support ETags and one byte range, with an 8 MiB file limit. The `x-caudra-content-hash` header supplies the SHA-256 hash for a later save. `POST write` takes `path`, UTF-8 `contents`, and `expected_hash`. A stale hash returns `412` without changing the file. Binary files cannot be edited as text. `POST create`, `rename`, and `delete` create entries, move them without replacing an existing entry, and remove files or empty directories.

Paths stay inside the checkout. Absolute paths, `..`, and `.git` entries are refused. The tree marks symlinks and reports their target kind. Reads and writes follow links only to targets inside the checkout, while rename and delete affect the link itself. Dangling links and escaping targets cannot be read or written. Reads and listings respect ignore files unless `include_ignored=true`. Mutations affect the files on the server directly, without an agent permission prompt.

Reads can run together. A mutation waits for overlapping reads and writes, and reads wait for a writer, for up to 5 seconds. A queued writer also holds back later reads, including polls from other tabs. Admission returns `409` only if that wait expires or a removal claims an overlapping worktree. A request waiting when a removal claims the root does not resume after that removal ends. Search and watch sockets hold no access claim for their lifetime. Their results are observations, not a checkout-wide snapshot, so keeping either socket open does not block saves.

Under `git/`, `GET status`, `log`, `diff`, and `branches` return repository state. Status separates staged, unstaged, and untracked paths. Log pages take `offset` and `limit`, up to 100 commits. Diffs take a `path` and a `target` of `working`, `staged`, `commit`, or `branch`. A commit needs `revision`, and a branch comparison needs `base`. `POST stage`, `unstage`, and `discard` take a `paths` array. `POST commit` takes a `message` and runs git with its hooks and signing settings. Hook failures return `422` with the command output. `POST push` uses the configured upstream, and `POST pull` allows only fast-forward updates.

Search and file changes use ticketed WebSockets. `POST search/ticket` or `POST watch/ticket` returns a one-use ticket for that worktree and stream. The matching `GET search/connect` or `GET watch/connect` takes the `caudra.workbench` and `caudra.ticket.<ticket>` subprotocols. Watch clients wait for `ready` before reading their initial state, then reload affected paths after each `changes` batch. Reconnects and batches with `resync=true` require a fresh read. Search requests carry `op: "search"`, a numeric `id`, and `query`, with optional `regex`, `case_sensitive`, `whole_word`, `include`, `exclude`, and `include_ignored` fields. Include and exclude filters are comma-separated globs. `op: "cancel"` cancels the matching `id`. Results end with `done`, which reports cancellation or truncation.

Project-wide replacement is available through the API only. Both replacement endpoints take `query` and `replacement`, with the same optional search fields above, without `op` or `id`. Queries cannot be empty. Each query, filter, and replacement is limited to 4096 UTF-8 bytes and cannot contain a NUL byte. Literal replacements keep dollar signs unchanged. Regex replacements accept `$1`, `${1}`, `$name`, and `${name}` capture references, with `$$` for a literal dollar sign. Matching is line-based, as in search.

| Endpoint | Response |
|---|---|
| `POST replace/preview` | `files` with each file's `path`, current SHA-256 `hash`, and `matches`. Each match has a one-based `line`, a one-based Unicode-character `column`, and the matched `before` text and replacement `after` text. `limit` is 1000 matches, `byte_limit` is 1048576 bytes of before and after text, and `truncated` says a limit omitted matches |
| `POST replace/apply` | Takes an additional `files` array of 1 to 1000 distinct `{path, expected_hash}` objects. Returns a `files` array with each `path` and `status`. `replaced` includes its new `hash` and replacement `count`. `stale` means the hash or contents changed and nothing was written to that file. `skipped` includes a `reason`. `failed` includes an `error` for a write that failed or could not be confirmed |

Apply changes every match in each selected file, including matches omitted from a truncated preview. It does not accept individual match selections. Files absent from the request stay unchanged. Each file is replaced atomically, but the request is not a transaction across files. A stale file does not prevent other files from changing. Retry only after reading the per-file results, and reload a file whose write could not be confirmed.

Replacement uses search's ignore rules, confinement, and 2 MiB input file limit. Output must fit the 8 MiB write limit. Preview omits files it cannot read as UTF-8 text. Apply reports `skipped` with `binary`, `too_large`, `vanished`, `ignored`, `excluded`, `no_matches`, or `unavailable`. Invalid queries, globs, hashes, or duplicate targets return `400`. Unconfined target paths return `403` before any file is written. Missing worktrees return `404`, and admission uses the `409` waiting rules above. A valid apply request returns `200` even when some files are stale or skipped.

## Session status

Attention pills prioritize approvals, input, active work, failure, an unfinished plan, and an unread completion. **Plan ready** means the loaded conversation has pending plan steps and no running turn. Switching sessions keeps their streams attached. A background turn that finishes shows **Finished · unread** until you open it in this tab.

The sidebar also shows where each open session runs, including sessions held by a TUI:

| Status | Meaning |
|---|---|
| **Working**, with a spinner | A turn runs |
| **Blocked: permission** | A tool waits for your approval |
| **Blocked: question** | A question or a form waits for your answer |
| **Blocked: sign-in** | The TUI waits for you to sign in to a provider |
| **Idle** | The session waits for a prompt |
| **Stopping** | The server closed the session, and it has not stopped yet |
| **Failed** | The last turn in the TUI failed, and nobody has looked at it yet |

A session a TUI has open also reads **in terminal**. The subagents a session runs are listed under it by name, up to eight, and a **+N more** line counts the rest. A row leaves when its subagent finishes.

The server learns what its own sessions do as they change. It asks the TUIs of your user on this machine once a second, and only while a page shows the sidebar, so a TUI's change shows, and a TUI that quits or is killed drops its **in terminal** mark, usually within about a second. While other TUIs do not answer, it can take up to 8 seconds. A TUI lists its sessions only while `serve` or `cross_session_messaging` is on under `[experimental]`. How TUIs list their sessions, and who can read that list, is described in [Cross-session messaging](/docs/messaging/). A TUI on Windows lists nothing, and a session on a remote workspace is not listed, so those show only **In a terminal**. A sandboxed session is listed. A TUI that does not answer within 2 seconds, such as one suspended with Ctrl-Z, shows only **In a terminal** until it answers again, and the others still show what they do.

The page reads `GET /api/status`, a stream of [server-sent events](https://html.spec.whatwg.org/multipage/server-sent-events.html), with its device token. It opens with a `snapshot` event, a list of every open session, and then sends a `status` event for each session that changed. Each one is `{"session": "…", "state": …, "subagents": […], "more": 0, "holder": "server"}`. `state` is `"working"`, `"idle"`, `"done"`, `"error"`, `{"blocked": "permission"}`, `{"blocked": "question"}`, `{"blocked": "auth"}`, or `null` where the holder does not say. `holder` is `"server"` or `"terminal"`, and `null` once the session is open nowhere. A session the server closed that has not stopped yet also has `"stopping": true`. A comment line every 15 seconds keeps the stream alive. A stream that falls 64 events behind is closed, and every stream ends after 10 minutes with a `renew` event. The page then opens a new one at once and keeps showing what it heard until the new snapshot replaces it. After it loses the server, it opens a new one too, waiting longer each time, up to 15 seconds. A stream is not bound by the 10-second connection lifetime, but it ends when its browser is [signed out](#devices) or its sign-in expires. At most 8 are open at once, and one beyond them gets `503 Service Unavailable`.

## Terminals

The **Terminal** panel holds a tab for each terminal the server runs. **New terminal** opens a new one in the directory of the picked project or worktree, or where the open session runs when no project is picked. Without either it is greyed out and says why. A terminal runs your login shell, from `$SHELL` or the shell your account names without it, as the user the server runs as. It gets the server's environment with `TERM=xterm-256color` and `COLORTERM=truecolor`, but without the variables that tie a shell to the terminal or editor the server was started in, such as `TMUX`, `ZELLIJ`, `TERM_PROGRAM`, `WT_SESSION`, and `NVIM`, and every variable whose name starts with `HERDR_`, `ORCA_`, `WEZTERM_`, `ITERM_`, or `GHOSTTY_`, Orca's tokens among them, since it does not run in that terminal. It also goes without the agent directories Orca sets in its own terminals, such as `OPENCODE_CONFIG_DIR` and `CODEX_HOME` when they hold the directory Orca recorded, and without `GIT_ASKPASS` and `GIT_EDITOR` when they point at VS Code's helpers. Your own settings stay, such as `ZELLIJ_CONFIG_DIR`, `WEZTERM_CONFIG_FILE`, and `HERDR_CONFIG_PATH`, and so do a `CODEX_HOME`, `GIT_ASKPASS`, or `GIT_EDITOR` of your own. The directories Caudra keeps its state in stay too, Orca's included. Every terminal also gets `CAUDRA_NAMESPACE` set to the [namespace](/docs/configuration/#directory-layout) the server uses, the one it was started with or else its default, so `caudra` in a terminal uses the server's config and finds the sessions the server shows. On Windows, names match whatever their case. On Windows it runs `%COMSPEC%`, `cmd.exe` without it. On a machine without graphics acceleration, or a browser without WebGL, terminals use a simpler renderer that shows 24-bit colours in the terminal's default colour. A link a program prints opens in a new tab when it is a web address; any other link does nothing.

Terminals run in the server, not in the page. A terminal you hide keeps running and its tab keeps up with it. Switching to a terminal's tab puts the keyboard in it, as does coming back to the browser window or tab while a terminal shows, unless you were typing in another field or a dialog is open. The arrow keys move between tabs without switching, and Enter or Space switches to the tab they are on. A reload, or the same server in another tab, shows each terminal's screen again from the last 2 MiB of its output, and the tab shows the terminal it showed before. When the page loses a terminal's socket, it reconnects and picks up where its screen left off, waiting longer each time up to four seconds. When output comes faster than the page can draw it, the page stops reading until it caught up, then picks up where its screen left off. Before any reconnect, the page first draws most of the output it already has, so a page that draws slowly does not pile up more. When the page falls more than 2 MiB behind reading output, it shows the latest 2 MiB. When the server closes a socket before the page has its replay, or answers with something the page does not expect, the page waits before it reconnects, as when it loses a socket. When the shell exits, its tab says **Exited** and shows its last screen until you close it. The × beside the tabs closes the shown terminal and ends what runs in it. One server runs at most 32 terminals. A terminal holds the worktree it started in until you close it, even after its shell exits, so that worktree is not [removed](#projects-and-worktrees) meanwhile.

**Open in terminal** in a session's header opens the session in Caudra's TUI, in a new terminal in the session's directory. The terminal runs the Caudra at the path the server started from, with `--session <id>`, rather than whichever `caudra` comes first on your `PATH`, so the TUI reads the server's sessions. After you upgrade Caudra, restart the server so its terminals run the same version as the server. When nothing is left at that path, the terminal does not open, and the error asks you to restart the server. The chat in the page lets go of the session first, so the TUI can open it. The page opens the terminal only once the server confirmed that the chat let go. It is greyed out while a turn runs, while the session loads, and while the chat reconnects to the server. It is also greyed out while the server has closed the session so its worktree could be removed, until you reopen it, and while another process holds the session open, until you quit it there. On a server started with `--ephemeral` it is always greyed out, since the server keeps its sessions only while it runs and Caudra in a terminal does not find them.

Closing a terminal hangs up on its shell and everything the shell started, and kills what is still running a second later, again and again for up to another second, so a program that keeps starting others ends too. On Linux, macOS, and other Unix systems that is every process in the terminal's session, background jobs included. A program that starts a session of its own, such as one started with `setsid`, is no longer part of the terminal and keeps running, and once the terminal closes its output shows nowhere. It does not hold up the close, even when it keeps the terminal open and never reads what you typed. On Windows the shell is killed, and the programs attached to its console end with it. Stopping the server closes every terminal the same way. A server killed outright, as with `kill -9`, closes nothing: programs in its terminals that ignore the hangup keep running.

Each terminal streams over a WebSocket at `GET /api/terminals/<id>/connect?cursor=<offset>`, with a ticket from `POST /api/terminals/<id>/ticket` that works once, for 60 seconds, and only for that terminal. The page offers it as a `caudra.ticket.<ticket>` subprotocol beside `caudra.terminal`, as the [chat](#chat) socket does. `cursor` is the offset into the terminal's output to replay from, or `-1` for output from now on. Every message is binary, and its first byte says what the rest is. `0x01` is output. `0x00` is JSON such as `{"cursor": 4096, "truncated": false}` once the replay is sent: `cursor` is where live output starts, and `truncated` says the server no longer had the output at the asked offset and replayed from the oldest it has, so the page clears its screen once it has drawn what came before. What the page sends is input to the terminal, at most 64 KiB a message, and a larger one closes the socket with `1009`. The page splits a paste into messages that fit. The page resizes a terminal with `PUT /api/terminals/<id>`. When the shell exits, the socket closes with `4404` after the last output. A page that reads output more slowly than the terminal writes it, so that the 2 MiB the server keeps no longer hold what the page has not read, is closed with `4408` and reconnects from its cursor.

## Built-in browser (experimental)

The server runs one Chromium per project, shared by you and the agent. The `browser` module of the `code` tool opens tabs, reads a page as an element list, clicks and types, runs JavaScript, and saves screenshots. Like the server, it needs `[experimental] serve = true`. A session in the server reaches the browser directly. A TUI session reaches it while a server runs for the same state directory, and otherwise the module says to start `caudra serve`.

Open **Browser** in the right panel, or in the phone's bottom bar, to see the project's tabs. Enter a URL or choose **Local ports** to open a dev server on the machine running Caudra. Tabs show their title, loading state, and owner. Back, forward, reload, and stop work on the selected tab. Selecting a tab adds `?panel=browser&tab=<id>` to the session link. A reload reattaches to that tab while the server still has it.

Each tab is **Agent**, **You**, or **Free**. An agent-controlled tab stays read-only until you choose **Take over**. **Hand back to agent** makes a user-controlled tab available again. While you control it, the agent cannot read or act on it. Agent-created tabs and title changes appear live. Hiding the panel or the browser window disconnects the viewer and leaves the project's browser running. When you return, the viewer reattaches without replaying earlier clicks or keystrokes.

Click the page to send it mouse and keyboard input. Press Escape twice to release the keyboard. On a phone, touch input reaches the page. Choose **Keyboard** to type into its focused field. Text paste and IME composition work through the viewer. Page alerts, confirmations, prompts, and select menus appear as controls above the viewer. The download list shows transfers on the server. File upload is not available in this panel yet.

The server looks for a browser in this order: `[browser] executable` in the global `caudra.toml`, the `CAUDRA_BROWSER`, `CHROME_PATH`, and `BROWSER_EXECUTABLE` variables, Chrome, Chromium, Edge, or Brave on `PATH` or in their usual install directories, then a Chrome for Testing or Playwright download. A project `caudra.toml` cannot set `[browser]`. The server downloads Chrome for Testing only when a signed-in browser sends `POST /api/browser/install` with `"consent": true`. The agent and the server secret cannot start a download.

When the server finds no browser, the panel offers the headless shell or full Chrome and downloads nothing until you choose **Download browser**. The download is 100 to 200 MB, depending on platform and version, and the panel shows its progress.

Each project gets its own browser profile under the state directory. The browser starts with the first agent call or viewer. It stops when no viewer has been open and no agent call has come for 5 minutes. The agent may open `http`, `https`, `data:`, and `about:blank` URLs only. Every tab has an owner. A tab the agent opens is the agent's, and input from a viewer on an unclaimed tab makes it the user's. The agent's calls on a tab the user controls fail until the user hands it back. Page text, titles, and console lines reach the model marked as untrusted.

A screenshot needs a `path`, and a relative one starts at the session's directory. Caudra writes the PNG there and returns the path and size. Reads such as `snapshot` and `console` ask for approval like other reads, and `open`, `act`, `evaluate`, and a screenshot ask like edits.

**DevTools** opens the selected tab's tools inside the panel, through the server's scoped proxy. It needs a full Chrome or Chromium, because `chrome-headless-shell` ships without the DevTools frontend. The panel draws streamed frames and raster favicons without loading the page's images or scripts into Caudra's own origin. Date, color, and other pickers that the browser draws itself never appear in the stream, so type into those fields instead. Over plain `http` from another device, copy and paste work only through the page's own copy and paste events. Windows is untested.

### DOM view (experimental)

The DOM view shows a tab as a copy of its page rather than as video. A recorder in the server's Chromium sends the page's DOM. The server removes scripts, event handlers, and `javascript:` URLs from it, and the web UI rebuilds it in a sandboxed frame where no page script runs. The frame loads images, fonts, and stylesheets through the server, which fetches them the way the tab does, with the tab's cookies. Clicks, typing, scrolling, and touch go to the element in the page that they aim at. The screencast stays the default and is always available.

Choose **DOM (experimental)** in the Browser toolbar, on desktop or phone, to show tabs in the DOM view. **Screencast** switches back, and the panel remembers the choice on this device. When the DOM view cannot show a tab, a notice says why, and that tab shows the screencast until you choose **DOM (experimental)** again.

The DOM view has these limits:

- Page scripts do not run in the copy. A menu that JavaScript opens on hover appears after a round trip to the browser.
- Canvas, WebGL, and embedded frames show as images that refresh 5 times a second. Clicks on them still reach the page.
- The first view of a page and each navigation take about half a second longer than in the screencast on a LAN.
- A page whose snapshot is larger than 8 MiB, a page that sends no snapshot within 5 seconds, and a document that is not HTML, such as a PDF, show in the screencast instead.
- A resource larger than 32 MiB does not load in the copy.
- A closed shadow root that a page created before the DOM view opened shows after the next reload. A closed declarative shadow root, `<template shadowrootmode="closed">`, never shows.

Scrolling the copy moves it at once, and the panel then sends the new position to the page. Date, color, and select controls open your browser's own pickers, and the chosen value goes to the page. On a phone, tap a text field in the copy to open the keyboard. Typing, paste, and IME composition reach the page.

The frame and its resources need no device token. The frame URL holds a ticket that works once, within 30 seconds. Each resource URL holds the viewer's capability and the number of a URL that the copy uses. The capability is a random 128-bit ID that stops working when the viewer closes.

## API

| Route | What it does |
|---|---|
| `POST /auth/login` | Trades a sign-in code, sent as `{"code": "…"}`, for a device token, returned as `{"token": "…"}`. It answers `500 Internal Server Error`, with why, when the server cannot save the browser's record |
| `GET /api/info` | Returns `version`, `pid`, and `started_at` as JSON |
| `POST /api/login-code` | Returns a fresh sign-in code, the server's `pid`, and the addresses other devices reach it at, as `{"pid": …, "code": "…", "addresses": ["100.64.0.2:22837"]}` |
| `POST /api/shutdown` | Stops the server and answers `202 Accepted` first |
| `POST /api/acp/ticket` | Returns a one-time ticket for the chat socket as `{"ticket": "…"}` |
| `GET /api/acp` | Opens the chat socket, as [Chat](#chat) describes. It takes the ticket instead of a bearer token |
| `GET /api/sessions/search?q=…&project=…&archived=…` | Searches stored sessions, as [Session search](#session-search) describes |
| `GET /api/sessions/held` | Lists the sessions another process holds open, as `[{"id": "…", "pid": …, "takeOver": true}]` |
| `POST /api/sessions/<id>/take-over` | Asks the TUI that holds the session to let go of it and opens it in the server, as [Take over a session](#take-over-a-session) describes. It takes `{"when": "idle"}` or `{"when": "now"}` |
| `GET /api/sessions/projects` | Lists the directory of every session on this machine that the sidebar can list, the most recently used first, as a list of absolute paths |
| `GET /api/projects` | Lists the [projects](#projects-and-worktrees) as JSON |
| `POST /api/projects` | Adds the directory sent as `{"path": "…"}`, an absolute path, and returns its project with `201 Created` |
| `GET /api/projects/<id>/worktrees` | Lists the project's checkouts, the main one first |
| `POST /api/projects/<id>/worktrees` | Creates a worktree from `{"branch": "…", "base": "…"}`, where both are optional, and returns it with `201 Created` |
| `DELETE /api/worktrees/<id>` | Removes a linked worktree and answers `204 No Content` |
| `GET /api/projects/<id>/sessions?cursor=…&archived=…` | Lists the sessions of a project's row, as the sidebar does, a page at a time |
| `GET /api/worktrees/<id>/sessions?cursor=…&archived=…` | Lists the sessions of a linked worktree's row, a page at a time |
| `GET /api/sessions/<id>` | Returns where a saved session works, as `{"cwd": "…"}` |
| `PATCH /api/sessions/<id>` | Pins, archives, or renames a saved session, as [Pin, archive, and rename](#pin-archive-and-rename) describes |
| `GET /api/status` | Streams what every open session does, as [Session status](#session-status) describes |
| `GET /api/terminals` | Lists the server's terminals as `[{"id": …, "cwd": "…", "command": …, "exited": false}]`. `command` is what the terminal runs, such as `caudra --session <id>`, or `null` for a login shell |
| `POST /api/terminals` | Starts a terminal from `{"cwd": "…", "command": "…"}` or `{"cwd": "…", "resume": "<id>"}` and answers `201 Created` with it. `cwd` must be an absolute path to a directory, or the answer is `400 Bad Request`. `command` is optional and runs through the shell. `resume` runs the Caudra at the path the server started from on that session, as [Terminals](#terminals) describes. A `resume` that is not a session id, or one sent beside `command`, gets `400 Bad Request`. A terminal beyond the 32 a server runs gets `429 Too Many Requests`, and one in a worktree being removed gets `409 Conflict`. `503 Service Unavailable` means the server cannot run terminals: it is stopping; it lost the thread that collects the exit of closed terminals' shells, so restart it; 8 or more threads of closed terminals are still running, so try again once fewer run or restart it; or, on macOS, the system cannot wait on a terminal's output |
| `PUT /api/terminals/<id>` | Resizes the terminal to `{"cols": …, "rows": …}`, each from 1 to 1000 |
| `DELETE /api/terminals/<id>` | Closes the terminal and ends what runs in it. A terminal that is still starting gets `409 Conflict` |
| `POST /api/terminals/<id>/ticket` | Returns a one-time ticket for the terminal's socket as `{"ticket": "…"}` |
| `GET /api/terminals/<id>/connect` | Opens the terminal's socket, as [Terminals](#terminals) describes. It takes the ticket instead of a bearer token |
| `GET /api/devices` | Lists the signed-in browsers, last used first, as `[{"id": "…", "label": "…", "created_at": "…", "last_seen": "…", "expires_at": "…", "current": true, "unsaved_sign_out": null}]`. `current` marks the browser that asked. Browsers signed out in a sign-out the server could not save come first until a save succeeds, with `unsaved_sign_out` set to `"file_removed"` when it removed `devices.json` instead, so a restart signs every browser out, or `"file_kept"` when it could not remove it either, so a restart signs that browser back in |
| `DELETE /api/devices/<id>` | Signs one browser out, as [Devices](#devices) describes, and answers `204 No Content`, or `404 Not Found` for an unknown `id`. When it could not save the sign-out, the browser is signed out all the same, and it answers `500 Internal Server Error` when it removed `devices.json` instead, or `507 Insufficient Storage` when it could not remove it either, as `unsaved_sign_out` then says. Either way, the same request for an `id` listed with `unsaved_sign_out` retries the save, and any save saves every sign-out not yet saved |
| `DELETE /api/devices` | Signs every browser out, spends every sign-in code and socket ticket not yet used, and answers `204 No Content`, or `500` or `507` as above |
| `GET /api/browser/<id>/status` | Returns the [built-in browser](#built-in-browser-experimental) of the project with that `id`: the executable or why none was found, whether it runs, its tabs, and the download progress |
| `POST /api/browser/install` | Downloads Chrome for Testing from `{"flavor": "headlessShell", "consent": true}` or `"full"`, which has DevTools, and answers `202 Accepted`. Only a signed-in browser may send it. The secret gets `403 Forbidden`, a body without consent `400 Bad Request`, and a second download while one runs `409 Conflict` |
| `GET /api/browser/ports` | Lists the local ports that answer HTTP, with the page title and the process, other than the server's own |
| `POST /api/browser/<id>/ticket` | Returns a one-time ticket for the viewer socket at `GET /api/browser/<id>/viewer/screencast`, which streams JPEG frames and takes input. `{"kind": "dom"}` returns one for `GET /api/browser/<id>/viewer/dom`, the [DOM view](#dom-view-experimental) |
| `POST /api/browser/<id>/dom/frame-ticket` | Trades the capability that a DOM view socket sent, as `{"capability": "…"}`, for the URL of the frame page as `{"url": "…"}`. An unknown capability gets `404 Not Found` |
| `POST /api/browser/<id>/devtools-ticket` | Returns the DevTools frontend page and a socket path that holds a one-time ticket, for one tab sent as `{"tab": "…"}` |

A project has an `id`, its `root`, a `name`, its `worktrees`, which is `null` outside git, and the `sessions` in none of its checkouts. A worktree has an `id`, its `root`, its `branch`, which is `null` on a detached `HEAD`, `main` for the main checkout, and its `sessions`. A session has its `id`, `title`, `cwd`, and `updated_at` in seconds. An ID stands for one path in the list and works only while the list holds that path, so an unknown ID gets `404 Not Found`. A path that is relative or names no directory, a branch name that git refuses, and a base that names no commit get `400 Bad Request`. A refused removal, a worktree that conflicts with what the repository holds, and a worktree route for a project outside git get `409 Conflict`. A conflict is a branch checked out in another worktree, a worktree directory that exists, or a repository with no commit yet to start from. A creation or removal while the server stops gets `503 Service Unavailable`. So does one while 64 git commands the server started are still starting, running or left behind, which says the worktree changes are stuck: restart the server. A failure of git itself or of the server's storage, such as a repository that git cannot read or sessions that could not move out of a removed worktree, gets `500 Internal Server Error`. Each error is one line of text that says why, with a newline in a file name or session title shown as `\n`. Creating or removing a worktree may take as long as git needs, so its request stays open until it answers, for up to 12 minutes.

A row's session list answers `{"sessions": […], "nextCursor": "…"}`, 100 sessions at a time, each with its `id`, `cwd`, `title`, and `name`, its first prompt. Each also has `pinned`, `pinOrder`, and `archivedAt`, as [Pin, archive, and rename](#pin-archive-and-rename) describes. Pinned sessions come first, lowest `pinOrder` first, then the others, newest first. Archived sessions are left out, and `archived=true` lists only them. Pass `nextCursor` back as `cursor` for the next page, which is the last when `nextCursor` is `null`. A cursor that no page returned, and an `archived` other than `true` or `false`, get `400 Bad Request`. `GET /api/sessions/<id>` answers `{"cwd": "…", "remote": false}` once no removal is moving the session, so it names the directory a removal moved it to, waiting for up to 12 minutes. A session still moving after that gets `503 Service Unavailable`, so ask again. A session in a remote workspace answers at once, with `remote` set to `true` and the directory it works in there. A session that was never saved gets `404 Not Found`.

Every `/api` route except the two sockets, `GET /api/acp` and `GET /api/terminals/<id>/connect`, needs the secret or a device token, sent as `Authorization: Bearer <token>`. The sockets take a ticket instead, and the pages and `POST /auth/login` need neither. `POST /api/login-code` and `POST /api/shutdown` take only the secret, so a signed-in browser gets `403 Forbidden` from them.

Every request that may change something, with `POST`, `PUT`, `PATCH`, or `DELETE`, `POST /auth/login` among them, and every socket must come from a page the server served. A browser names the page's origin in the `Origin` header, which must be `http://` and the address the request names in its `Host` header, or an origin that `allowed_origins` in [`[serve]`](/docs/configuration/#serve) lists. Comparing with `Host` rather than the port the server listens on lets a page reached through an `ssh -L` tunnel work. Any other origin gets `403 Forbidden`. A request without `Origin`, such as one from a script, passes only with the secret. No response may be cached except the web UI's files, as [Web UI](#web-ui) describes. The page loads only its own scripts and styles, no other site may frame it, and it sends no referrer.

### Session search

`GET /api/sessions/search` searches the same history index as `/search` in the TUI. Before it searches, it indexes sessions that are new or changed since the last search, for up to 1.5 seconds, so a session you just started is found too. `q` holds the words to search for, and a request without them gets `400 Bad Request`. `project` is optional. It takes the absolute path of a directory and keeps the sessions of the project that directory is in, with its linked worktrees. Without it, every project is searched. Only sessions the sidebar can list match, so a session that runs in a remote environment never does. Archived sessions match only `archived=true`, which searches them alone, and an `archived` other than `true` or `false` gets `400 Bad Request`. The reply lists up to 50 sessions, best match first, each once, as `id`, `title`, `cwd`, the directory the sidebar lists the session in, `time` of the match, `snippet`, `pinned`, `pinOrder`, and `archivedAt`. The snippet is a list of `{"text": "…", "matched": true}` parts, where `matched` marks the searched words, so a page shows it as text rather than markup. No match is an empty list.

`GET /api/sessions/held` lists the sessions that another live process, such as a TUI, holds open, so the page can show that it cannot open them. Sessions the server runs itself are left out. `pid` is `null` when the holder did not record its process ID, such as an older Caudra. `takeOver` says whether the server can ask the holder to let go, which it can only on Linux and macOS.

`POST /api/sessions/<id>/take-over` answers `{"writeVersion": …}`, the version of the session's last save, once no other process holds the session, that save is stored, and the server has opened the session with everything the TUI saved. `when` defaults to `"idle"`. A session no other process holds answers at once without asking anyone or opening it, for the page to open, and one the server has open already answers at once. The server closes a session it opened for a take-over when no connection attaches to it within a minute. An unknown `id`, or one that was never saved, gets `404 Not Found`. A holder that kept the session or cannot be asked, a session the server could not open, one that a worktree removal is still moving or the server is deleting, and a second take-over of the same session while one is under way get `409 Conflict`. A TUI that does not let go within 10 seconds, and a take-over that does not finish within 28 seconds, get `504 Gateway Timeout`. A take-over while another process that stopped responding keeps the lock every session takes for 2 seconds, and one while 8 take-overs are already under way on the server, get `503 Service Unavailable`, so try again shortly. Platforms other than Linux and macOS get `501 Not Implemented`. A take-over goes on when the page that asked for it leaves. Each error is one line of text that says why.

### Pin, archive, and rename

`PATCH /api/sessions/<id>` changes how a saved session is listed, in the server and in the TUI's session picker. The body takes any of these fields, and a field left out stays as it is:

| Field | What it does |
|---|---|
| `pinned` | `true` pins the session after every other pinned session, or keeps its place when it is already pinned. `false` unpins it |
| `pinOrder` | Pins the session at this place. Lower numbers list first. Pinned sessions may share a place, and the newer one lists first |
| `archived` | `true` archives the session, and `false` brings it back. Archiving it again keeps the time it was first archived |
| `title` | Renames the session. Line breaks and runs of spaces become one space. The TUI shows the new title, and a generated title never replaces it |

The answer is `{"id": "…", "title": "…", "pinned": true, "pinOrder": 3, "archivedAt": null}`, with `title` only when the change named one. `pinOrder` is `null` for a session that is not pinned. `archivedAt` is the time the session was archived, in Unix seconds, or `null`. Pins and archive times are saved in `caudra.db`, so every Caudra that uses the same state directory sees them, and ACP's [`session/list`](/docs/acp/#sessions) reports them. A pinned session is kept by [retention](/docs/sessions/#retention), as one pinned with `caudra storage pin` is.

A rename needs the session closed. While a process has it open, the server included, the request gets `409 Conflict` and changes nothing. A page renames a session the server has open with [`_caudra/session/rename`](/docs/acp/#sessions) on its chat socket instead, and every tab that has the session open shows the new title. A body with none of the fields, `"pinned": false` with a `pinOrder`, a blank title, or a title over 1 KiB gets `400 Bad Request`. A field the body does not take gets `422 Unprocessable Entity`. A session that was never saved gets `404 Not Found`.

## Stopping

`Ctrl+C`, `SIGTERM`, `SIGHUP` (which closing the terminal sends), and `POST /api/shutdown` run the same stop. Windows has no `SIGTERM` or `SIGHUP`, so there the server stops on `Ctrl+C`, when you close its console window, or on the API call. The server stops accepting connections, removes `serve.json` while it still names this process, removes its socket, closes its port, gives open connections up to one second to finish, closes every chat and terminal socket, stops the sessions, lets go of the lock, and prints `Caudra server stopped` when its terminal is still open. While the sessions stop, the server closes every terminal, as [Terminals](#terminals) describes, and then finishes a worktree still being created or removed, which can take up to 12 minutes, and past a second it prints that it is finishing it. It starts no other creation or removal meanwhile. The `Ctrl+C` that stops the server, or on Linux and macOS a closed terminal, does not reach the git that does the work, or the hooks it runs. Press `Ctrl+C`, or send another stop signal, to stop without waiting: the server then kills that git and its hooks, though a hook that detaches into a session or process group of its own keeps running, and leaves the worktree as they left it. What else the server is still doing, such as asking the TUIs what they do, then gets 3 seconds to finish, and the sessions get 10 seconds more to stop. When a worktree change, or a git it ran that outlived its time limit, is still running, that work is still running after its 3 seconds, a session fails to stop or they run out of time, or a session that closed for a removal is still stopping or failed to stop, the server prints which, keeps the lock, and exits with an error, so the lock goes only with the process and no new server starts beside sessions that may still be running. A server started with `--ephemeral` that could not stop its sessions leaves its temporary state behind, since they may still write to it. On Linux and macOS, a later `--ephemeral` run removes it once that server's process is gone, but only a run that keeps its temporary state in the same folder, and only when other users cannot rename what is in that folder. On a file system that takes no file locks, such as some network file systems, an `--ephemeral` run starts with a warning, and no later run removes what it leaves. Anything left elsewhere stays until you delete it.

To keep the server running after you close the terminal on Linux or macOS, start it with `nohup caudra serve &`. It then ignores `SIGHUP`, and you stop it with `SIGTERM` or the API call. `nohup` writes the sign-in link to `nohup.out`, or run `caudra serve` again for a fresh one.

## While the server runs

A running server counts as a running Caudra, like a TUI. `caudra config migrate` writes nothing and names the server's process ID, and other Caudra processes leave global config upgrades for later. Stop the server first when you need either. See [Config file versions](/docs/configuration/#config-file-versions).
