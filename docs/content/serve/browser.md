---
title: "Built-in browser (experimental)"
description: "The Chromium browser that Caudra Serve runs for its projects, shared by you and the agent."
---

The server runs Chromium for its projects, shared by you and the agent. One browser runs per [profile](#browser-profiles), and each project uses one profile. The `browser` module of the `code` tool opens tabs, lists a page's controls, clicks and types, reads a page as Markdown, runs JavaScript, saves screenshots, and can hand a goal to the [decision engine](#browser-runs), which drives the page step by step while you watch. A session in the server reaches the browser directly. A TUI session reaches it while a server runs for the same state directory, even when the TUI is linked to a hub, and otherwise the module says to start `caudra serve`.

Each page of the project's browser has a [center tab](/docs/serve/web-ui/#center-tabs). A page that no layout shows gets a tab while the project, one of its worktrees, or **All projects** is picked. **New browser tab** in the **New tab** menu opens a page in the browser of the session's project, and first adds the session's directory as a project when it is not one. With no session open and no project picked, **New browser tab in…** lists every machine's projects to open it in.

A blank page lists the HTTP servers that you run on the machine running the project's browser. Servers started in the project or one of its worktrees come first, then other dev servers. Other ports that answer HTTP are folded under **Other HTTP ports**. The list refreshes every 5 seconds while it is shown, and **Refresh** asks at once. **Recent pages** below it shows the last 8 pages this web browser showed for the project. Choose a row to load it, or enter a URL. **Local ports** in the browser menu (⋮) lists the same servers while another page shows. Caudra finds servers on Linux and macOS. On other systems the list is empty. **Grab** and **Screenshot** wait until a page loads.

A tab shows its page's title, whether it is loading, and **Agent** while the agent controls it. Back, forward, reload, and stop work on the shown page. A reload reattaches each tab to its page while the server still has it.

The toolbar keeps the address, **Grab**, **Screenshot**, and **Console** in one row, or two when the panel is narrow. The browser menu holds **Add to session**, the view, **Local ports**, **DevTools**, and **Take over** or **Hand back to agent**. On a panel 480 pixels wide or less, the **Screenshot** choices and **Console** move into the browser menu too.

The toolbar shows whether a tab is **Agent**, **You**, or **Free**. Press it to switch. On an **Agent** or **Free** tab it makes the tab yours, and the session that used it [waits for you to hand it back](#take-over-and-hand-back). On a tab you control it hands the tab back, as **Hand back to agent** in the browser menu does, and the tab is free again when no session waits for it. While you control a tab, the agent cannot read or act on it. Title changes appear live while a page shows. A page the agent opens gets its tab at once while another page of the project shows, and within five seconds otherwise. Hiding a page's tab or the browser window disconnects its viewer and leaves the project's browser running. When you return, the viewer reattaches without replaying earlier clicks or keystrokes.

Click the page to send it mouse and keyboard input. The mouse pointer changes as the page sets it, such as a hand over a link or a text cursor over a field. Drag across text to select it. Double-click selects a word, and triple-click selects a paragraph. `Mod+C` copies the selection. Press Escape twice to release the keyboard. On a touch screen, touch input reaches the page, and **Keyboard** in the corner of the screencast types into its focused field. Text paste and IME composition work through the viewer. Page alerts, confirmations, prompts, and select menus appear as controls above the viewer. File upload is not available in the viewer yet.

A page saves its downloads on the server, not on your device. The downloads button in the toolbar shows how many the project has and lists them. For a finished download, **Open** opens the file from the project's **Downloads** folder in the viewer for its type. **Copy path** copies where the file is on the server. **Download** saves it to your device. **Save to project** copies it into a worktree at a path you pick, up to 8 MiB. **Add to** and a session's title adds an image or a text file to the session the tab adds to. When a download finishes while you watch, a notice above the page offers the same actions. The list holds the downloads since the server started.

The server keeps each download in Caudra's state directory, in `browser/files/<profile>/downloads/`, or in `browser/files/<profile>/incognito/<context>/` for an incognito tab. A page chooses the file name it suggests, so the server names each file by the download's id instead. A finished download also appears in `browser/project-downloads/<project>/` as a hard link named by its id and the extension of the suggested name, such as `5c1d….pdf`. That folder is the **Downloads** folder under **Caudra** in **Files**, and **Copy path** copies the file's path there. Caudra deletes an incognito tab's downloads and their links when the tab's context closes.

Choose **Grab**, then click or tap an element in the page to add it as a chip to the session the tab adds to. The page highlights the element under the pointer, and Escape cancels. Shift-click adds the element and keeps Grab on, so you can pick several in a row. The chip gives the model the element's selector, tag, size and position, visible text, the styles that differ from browser defaults, and up to 2,000 characters of its HTML. It also says where the element comes from in the page's source, on any page:

- the code that created the element, with up to two of its callers
- up to five event listeners on the element, and the code each one runs
- up to five CSS rules that match the element, and the stylesheet line of each
- the line of the page's HTML that holds the element, when the element came from the HTML
- the component stack and source file from React, Vue, Svelte, Angular, or Astro in development, or from a `data-insp-path` or `data-v-inspector` attribute
- the seven lines of source around the most specific of these locations

The server reads each location through the page's source maps, so the chip names the file you edit, such as `src/components/card.tsx` or `src/styles.scss`, rather than the bundle. Neither the page nor your app needs anything installed. The server records the code that creates elements only for pages on a development address: a `file:` URL, a one-word host name such as `localhost` or `box`, a `.localhost`, `.local` or Tailscale `.ts.net` name, or a loopback, private or Tailscale IP address. It has no record for elements a page created before the server attached to its tab, so reload the page to get one. In the screencast, Grab needs control of the tab. In the DOM view, picking sends the page no input, so Grab also works while the agent controls the tab.

**Screenshot** captures the page and opens it in the [image editor](/docs/serve/composer/#image-editor). Choose **Select area** and drag a rectangle over the page, or choose **Visible page** or **Full page**. Escape cancels an area selection. In the editor, **Add** puts the screenshot in that session's message box as an image, with any marks you drew, and **Cancel** or Escape discards it. Each screenshot also adds a **Screenshot elements** chip, which lists up to 20 elements in the image with their selector, tag, role, text, and size and position in image pixels, plus the component and the source file and line of each element when the page has them. For a selected area, the chip also describes the element that best matches the area the way Grab does, so a box drawn around a card gives the model that card. The list of marks the model receives names the page element each mark points at or surrounds. Remove the chip like any other to send the image alone. Screenshot works in both views and does not take control of the tab, so it also works while the agent controls it. Images are at most 2 pixels per CSS pixel and 4,096 pixels on their longest side. **Full page** captures up to 4,096 CSS pixels of the page's height, and a page that sizes itself to the window height may redraw during the capture. The server sends a JPEG when the PNG is over 4 MiB, and refuses the screenshot when the JPEG is over 4 MiB too.

In the DOM view, right-click an element to add it or the selected text to that session, or to copy its text or the address of the link it is in.

**Console** in the toolbar counts the tab's errors and warnings. It opens a list below the page, or a sheet on a phone, of the tab's console messages and uncaught exceptions. Drag the sheet's header down to close it. Filter it by level, clear it, or choose **Cite** to add a message to that session. It keeps the newest 300 messages logged while the page's tab shows. Drag the edge above the console or DevTools to resize it, and the page remembers the size on this device.

**Add to session** in the browser menu names the session that Grab, Screenshot, Cite, and the DOM view's menu add to. Each browser tab keeps its own choice. Without one, the tab adds to the open chat when that session works in the tab's project, and otherwise to a session that waits for the tab, asks to act in it, or works in the project, as the [picker](/docs/serve/composer/#add-to-a-session) ranks them. The submenu lists the suggested sessions with the number of attachments in each draft. Choosing one there, or in **Choose session…**, adds nothing and makes the tab add to it from then on. **New session in** the project starts a session for the tab to add to. Adding keeps the page in front, and every confirmation names the session and offers **Open chat**, which opens that session's chat. While another tab shows, the **Chat** tab counts the attachments waiting in the open chat's draft.

A control that cannot act right now is dimmed. Its tooltip says why, and pressing it shows the reason again.

The server looks for a browser in this order: `[browser] executable` in the global `caudra.toml`, the `CAUDRA_BROWSER`, `CHROME_PATH`, and `BROWSER_EXECUTABLE` variables, Chrome, Chromium, Edge, or Brave on `PATH` or in their usual install directories, then a Chrome for Testing or Playwright download. A project `caudra.toml` cannot set `[browser]`. The server downloads Chrome for Testing only when a signed-in browser sends `POST /api/n/self/browser/install` with `"consent": true`. The agent and the server secret cannot start a download.

When the server finds no browser, opening a browser tab starts a download of full Chrome for Testing, which has DevTools. If the download fails, **Download browser** tries again, and **Download options** picks the smaller headless shell instead. **Download options** also says why the server found no browser. The download is 100 to 200 MB, depending on platform and version, and the tab shows its progress.

A profile's browser starts with the first agent call or viewer of a project that uses it. It stops when no viewer has been open and no agent call has come for 5 minutes. The agent may open `http`, `https`, `data:`, and `about:blank` URLs only. Every tab has an owner. A tab the agent opens is the agent's, and input from a viewer makes a tab the user's. The agent's calls on a tab the user controls fail until the user hands it back, and a call under way when the user takes the tab over returns nothing from the page. The agent's `status` lists such a tab without its address, title, or icon, and the agent never sees a download that started in it. Page text, titles, and console lines reach the model marked as untrusted.

Tab ids read like `tab_github-pulls`. `browser.open(url, { name: "docs login" })` opens `tab_docs-login`. Without a name, the id comes from the page's site and path, and a [run](#browser-runs) names its new tab after its goal. Tabs you open and popups get three random words, such as `tab_brave-quiet-otter`. A second tab with the same name gets `-2`, and no id repeats while the server runs, even after its tab closes. A tab reopened after a crash keeps its id.

The browser runs inside Chromium's sandbox. On Linux, the sandbox cannot run when Caudra runs as root, or when the system forbids unprivileged user namespaces, as AppArmor does on Ubuntu 23.10 and later and many containers do. The browser then does not start. Agent calls, `render.screenshot`, and browser tabs give the cause and the fix. To run the browser without the sandbox, set `allow_unsandboxed = true` under `[browser]` in the global `caudra.toml`. A page that exploits a Chromium bug then runs with the rights of the user who runs the server. While the setting is in effect, browser tabs show a warning with the cause.

Many sites refuse a headless browser. The browser therefore sends its own user agent and client hints with `HeadlessChrome` changed to `Chrome`, from its tabs, their workers, and the pages `webfetch` loads in it. To send another user agent, set `user_agent` under `[browser]` in the global `caudra.toml`. Caudra sends it as written, without client hints.

A screenshot needs a `path`, and a relative one starts at the session's directory. Caudra writes the PNG there and returns the path and size. `status`, `observe`, `read`, `console`, `network`, and `wait_for` ask for approval like other reads. `open`, `navigate`, `perform`, `evaluate`, `dialog`, `run`, `step`, `handoff`, and a screenshot ask like edits. An [upload](#browser-uploads) asks to read each file it sends.

**DevTools** in the browser menu opens the shown page's tools inside its tab, through the server's scoped proxy. It needs a full Chrome or Chromium, because `chrome-headless-shell` ships without the DevTools frontend. The viewer draws streamed frames and raster favicons without loading the page's images or scripts into Caudra's own origin. Date, color, and other pickers that the browser draws itself never appear in the stream, so type into those fields instead. Over plain `http` from another device, copy and paste work only through the page's own copy and paste events. Windows is untested.

## Browser profiles

A profile keeps cookies, logins, history, and downloads. Each project starts with a profile of its own, named `project-<id>`. A named profile can serve several projects, which then share its logins while each project keeps its own tabs. Name a profile with 1 to 64 lowercase letters, digits, `-`, and `_`, starting with a letter or digit.

The **Browser profile** picker in the toolbar lists the profiles, makes one, and switches the project to it. Switching closes the project's tabs and stops the old profile's browser, which keeps its cookies. The same works from a terminal while a server runs:

```sh
caudra browser profile list
caudra browser profile create work
caudra browser profile use work --project ~/src/shop
caudra browser profile use            # back to the project's own profile
caudra browser profile delete work    # deletes its cookies, history, and downloads
```

The agent opens a tab in a named profile with `browser.open(url, { profile: "work" })`, and `browser.status()` names the project's profile and lists the named ones. A lock file under the state directory keeps a second Caudra process from running or deleting a profile that one process uses. The state directory must sit on a file system with file locks, so the browser refuses to start on one without them.

## Incognito tabs

**New incognito tab** in the browser menu, or `browser.open(url, { incognito: true })`, opens a tab in a throwaway browser context. It sees none of the profile's cookies or storage, and what it stores goes when its last page closes. A popup keeps the context open after its opener closes. Downloads of an incognito tab land in a directory of their own, which the server deletes with the context. Filter lists apply to incognito tabs, and extensions never run in them. After a browser crash, the server reopens only the tabs of the profile itself.

## Observe, act, and read {#browser-observe-act-and-read}

`browser.observe()` lists the elements of a page that the agent can act on, through open shadow roots and same-origin frames. Each element has an `id` such as `e12` and a `guard`, with its role, label, value, state, position, and the ops it takes. `observe` also returns the text in view, within a budget, and says what it left out. Password and one-time code fields carry no value. With `marks: true`, it saves a screenshot with a numbered box on each element in view, and `crops` saves images of chosen elements.

`browser.perform(op, { element, guard })` runs one op as your input would: `click`, `type`, `select`, `press`, `scroll_up`, `scroll_down`, or `wait`. It refuses when the element changed or left the page since the observation, or the page reloaded, and a click refuses when another element covers its target and names that element. `{ label, role }` in place of `element` and `guard` names the element by its label: an exact match first, then a label that starts with it. When no element or several match, the op does not run and the answer lists the candidates. Elements that the observation leaves out count too, and on a page too large to scan whole, a label is refused. `type` replaces what the field holds, rich text editors included. `press` takes a key or a combination such as `Control+A` or `ControlOrMeta+A`, where `ControlOrMeta` is Command on macOS. After the op, it waits for the page to settle and reports any navigation, dialog, new tab, or download, and lists up to 20 elements the op changed, added, or removed.

`browser.navigate` and `browser.open` take `wait_for: { text, selector, url, timeout_ms }` and wait after the load until the page shows it. `waited.met` says whether it did. `browser.wait_for` answers `met: false` when its time runs out. A wait takes one of `text`, `selector`, and `url`, a selector the page cannot parse fails the call, and a dialog ends the wait with the dialog. When the page asks before it unloads, or opens another dialog, `navigate` returns the dialog at once. The agent then answers it or leaves it to you.

`browser.read()` returns what a page says as Markdown or text. It runs the same extraction as `webfetch` on the HTML that the page's scripts left, so it works on pages that render in the browser and on pages behind a login. `selector` reads only the first element that matches. `low_signal: true` means it found little readable text, and `observe` suits such a page better. `browser.read({ download })` returns the text of a finished PDF download, within the PDF limits of `webfetch`, and a CSV, JSON, text, or Markdown download as it is, up to 6 MiB. It picks by the file name the page gave.

The browser keeps downloads outside the project, and the agent never learns where. `browser.save(download, path)` copies a finished download into the project, and asks to write the file as `screenshot` does. When `status` or `perform` lists downloads, the answer reminds the agent of `save` and `read`.

## Browser uploads

`browser.upload(files, { selector })` attaches files from this machine to a file input, as if you picked them. Chromium reads them from disk, and the page gets the same events as a real pick. Nothing leaves the machine until the page sends its form. Name the input with `element` and `guard`, with `label`, or with a CSS `selector`, which also finds an input that the page hides. When a button opens a file dialog, the agent clicks it with `perform`, then calls `upload` without naming an input to answer the dialog. An input without `multiple` takes one file, and one upload takes at most 16 MiB. The answer lists the name and size of each file the input holds.

The page can send an attached file anywhere, so an upload asks to read each file even inside the project, and file read deny rules apply to it. When the agent can reach no input or dialog, it hands the tab to you with `handoff` so you pick the file.

## Browser runs

`browser.run(goal, { url, inputs })` drives a tab toward a goal in one call. The decision engine picks each action and its target from the page, and the driver checks each answer before it acts. An action needs a confidence of 0.7. Between 0.6 and 0.7, the driver compares the likeliest actions in a second request, and below that it stops for guidance. When the engine judges the goal met, a fresh look at the page must confirm it. A run takes at most 60 actions and 120 decisions per call unless `max_steps` and `max_decisions` say otherwise, and `allowed_origins` stops it on a page outside them before any of that page reaches the engine. A screenshot taken while the page navigated is left out. `browser.step` makes one decision and takes at most one action, so the agent can check the page between steps.

A result has a `status`:

| Status | Meaning |
|--------|---------|
| `done` | The page shows the goal met. |
| `needs` | The run waits for `text` for a field, `guidance`, or the `user`, such as for a dialog or a pause. |
| `waiting` | You hold the tab, because you took it over or the run met a human check such as a captcha. The session waits for you to [hand it back](#take-over-and-hand-back). |
| `blocked` | The run cannot go on, and `reason` says why. |
| `limit` | The call used its steps or decisions. |
| `agent` | No engine drives the run, and `observation` holds the page for the agent to drive with `observe` and `perform`. |

A run's id comes from its goal: a run toward "Sign in to staging" is `brn_sign-in-staging`, and another run toward the same goal gets `-2`. No two runs share an id until the process that ran them restarts. A run that did not finish waits for `browser.run({ resume: run, text, guidance, inputs })`. Only the session that started it can resume it. The process that ran it keeps up to 32 waiting runs in memory, 8 per session, and drops the one used longest ago first. A restart forgets them, and a run started outside a session is never kept. A cancelled call ends the run's drive of its tab and keeps the run for resuming. `steps` lists the call's actions with the engine's confidence and where typed text came from, never the text itself.

`[browser] driver` in the global `caudra.toml` picks who drives a run that names no `driver`:

| Driver | Who picks each step |
|--------|---------------------|
| `auto` | The decision engine while an endpoint is active and its `browser` feature is on, else the calling agent. This is the default. |
| `decisions` | The decision engine. A run fails when no endpoint is active or its `browser` feature is off. |
| `agent` | The calling agent. The run returns `status: "agent"` at once. |

Each decision request carries the goal, your guidance, the run's latest steps, the page's URL and title, and a table of its elements under opaque ids. Caudra redacts secrets from that text before sending it. The names of `inputs` reach the engine, and their values do not. Once the run types a value into a field, the next look at the page shows it in that field's row and in the screenshot, except in a password or one-time code field. When the endpoint takes images and the run does not set `images: "off"`, the request also carries a screenshot of the viewport with a numbered box on each element. Caudra sends screenshots unredacted, because it cannot redact what an image shows. See [Decision engine advice](/docs/permissions/auto-mode/#decision-engine-advice) for the endpoints that receive them and how to turn them off.

A field gets its text from the first of these:

1. The `inputs` value that the engine picks for the field.
2. The Browser [model job](/docs/providers/#model-jobs), Fast unless you bind it. It writes the text from the goal, your guidance, and the field's label and nearby text, which reach that model's provider. It never writes into a password or one-time code field.
3. The calling agent: the run stops with `needs: "text"` and names the field.

A password or one-time code takes only text that the caller passed in `inputs` or with `resume`. An input typed into one goes into no other field. Text passed with `resume` goes once into the field the run stopped on, and only while the same page shows it. A run takes at most 32 `inputs`, each named in at most 64 characters.

## Co-drive a run

A tab that a run drives shows **Agent is driving. Take over to use the page.** above the page. [Taking the tab over](#take-over-and-hand-back) ends the run's call with `status: "waiting"`. To guide the run and leave the tab to it, use the controls instead. **Pause** stops the run before its next action, **Step** lets one action through, and **Resume** lets it go on. The steer box sends the run up to 500 characters that join its goal as guidance. When the engine cannot act on what you said, the run stops for guidance and quotes your words. Over the page, a box marks the element that the run acts on next, and a list shows the five likeliest actions with their probabilities. One run drives a tab at a time: another run cannot start on it until the first ends or waits for you, and only the run that drives the tab reads what you steer it with.

A paused run waits up to 30 seconds per call for you to resume it. It then returns `needs: "user"`. When a run stops for you, the tab shows why with **Resume** until the agent resumes it, and with [push notifications](/docs/mobile/#push-notifications-experimental) on, your devices get **Waits for you in the browser**. The server keeps this state in memory, so a restart forgets why a tab waits.

## Take over and hand back

Watching never takes a tab from the agent. A click, tap, typed key, or paste on a tab that the agent uses never reaches the page. A bar above the page says **The agent is driving this tab, so the page ignored that. Take over to use it yourself.** and offers **Take over** and **Keep watching**. Scrolling, swiping, arrow and page keys, shortcuts, and resizing the panel ask nothing and leave the agent's page as it is. To take the tab, choose **Take over** in that bar or in the browser menu, press the **Agent** chip, or navigate from the toolbar. Input on a tab no one controls makes it yours. When the agent is in the middle of an action, your first input after you take over waits until the action finishes. After about 10 seconds the panel says **The agent's action is still running. Try again in a moment.** and drops that input, and the tab stays yours. Input that is still waiting when you answer a page dialog, or when the page moves to another document, is dropped too, and the panel says **The page changed before your input reached it. Try again**. Nothing hands the tab back by itself, however long you leave it.

The session that last used the tab then waits for it. Its next call on the tab fails and tells it to end its turn, and Caudra wakes the session when you are done. While it waits, the session cannot open another tab for the same work. Other sessions are told to use another tab, and a caller outside any session to ask you for it. A subagent's wait wakes the main agent.

The agent asks for a tab itself with `browser.handoff(reason, { tab })` when a step needs you, such as a login, a 2FA code, or a captcha. A run that meets such a check does the same. The tab becomes yours, and with push notifications on, your devices get **Waits for you in the browser**.

While a session waits, a banner above the page says **You're driving. The agent is waiting for this tab.** When the agent asked, the banner says **The agent asks:** and its reason. The banner names the session by its title when it has one. Choose one of its controls when you are done:

- **Hand back** gives the tab to the waiting session and starts a new turn in it. Type up to 500 characters in the note field first to tell the agent what you did. The agent learns whether the page changed and which origin and title it shows now, never what you typed in the page. It observes the page again before it acts, and resumes a waiting run with `browser.run({ resume })`.
- **Stop the agent here** keeps the tab yours and tells the session to stop using it.

When the tab closes or the browser stops, the session hears that the tab closed. When you cancel the wait in the session, or the session closes while it waits, the session tells the server. The tab stays yours, the banner names no waiting session, the session may open tabs again, and **Hand back** only frees the tab. The server keeps who waits for a tab in memory, so a server restart ends every wait. A session in a terminal that cannot reach the server for about 30 seconds stops waiting and hears why.

## Approve an action

When you ask the agent to check with you before a step such as sending, buying, posting, or deleting, it can ask you to approve that action in the page. A banner above the page names the session and its reason, and shows the action, such as **Click "Send"**. Long text ends in **…** where the banner cuts it short. It never shows what the agent types into a password field, or a key that types a character there. An outline marks the element where it was when the agent asked. The agent cannot read or act on the tab until you answer:

- **Approve** runs the action as the agent's. When the element changed or left the page since the agent asked, or the page reloaded, the action does not run, and the agent hears why.
- **Reject** tells the agent no. Type up to 500 characters in the note field first to say why.
- **I'll do it** makes the tab yours, and the agent waits for you to [hand it back](#take-over-and-hand-back).

Taking the tab over also ends the approval without running the action. When you answer after the agent's call has ended, your answer starts a new turn in the session. Closing the tab, cancelling the call or the wait in the session, or closing the session ends the approval, and an action you approved that has not started never runs. Other sessions' `browser.status()` lists the tab as `awaiting_approval`, without its page or the action. With [push notifications](/docs/mobile/#push-notifications-experimental) on, your devices get **Waits for you in the browser**.

## Inspect network and performance

The agent can debug its tabs the way you would in Chrome's DevTools. Answers come back as short summaries, with functions and elements named in the project's source files when the page ships source maps.

`browser.network()` lists the requests of a tab's page, its dedicated workers, and its frames from other sites, one row per redirect hop, with status, timing, size, and cache use. A summary names failures, the slowest requests, repeated requests, and the ones that block rendering. `browser.request(id, { body: true })` adds the headers, the timing breakdown, the script that started the request, and the response body. `browser.har()` writes the requests as a HAR file. The answers mask tokens, cookies, authorization headers, and sign-in bodies as `<redacted, N chars>`. When the task needs a secret itself, the agent passes `reveal` with its reason, and the browser panel asks you to approve, as for [an action](#approve-an-action). The agent never sees requests made while you held the tab.

`browser.emulate()` slows a tab's network or takes it offline, slows its CPU, or turns its cache off. The emulation ends when you take the tab over, when the agent hands it to you, and when the tab closes. CPU throttling slows the tab's whole renderer process, which other tabs may share. `browser.route({ url })` blocks, answers, or delays the tab's requests to `url`, to test how a page handles an error or a slow API. A request that the profile's [filter lists](#filter-lists) block stays blocked whatever a route says. Routes stay when you take the tab over. They end when the agent or you remove them, when they have answered the number of requests the agent set, or when the tab closes. The toolbar shows a badge while a tab emulates or has routes, and its popover clears them without taking the tab from the agent.

`browser.measure({ reload: true })` records a reload and returns web vitals, the work the load cost, and its requests. For longer work, the agent starts a capture with `capture_start` and stops it with `capture_stop`:

| Kind | Records | Summary |
|------|---------|---------|
| `cpu` | A CPU profile | The functions with the most time, split into project code, libraries, and garbage collection |
| `trace` | A DevTools performance trace | Long tasks, forced layouts, LCP, layout shifts, and the main thread's time |
| `heap_sampling` | Allocations | The functions that allocated the most memory still alive |
| `coverage` | JavaScript and CSS use | Used and unused bytes per script and stylesheet |

A `cpu` capture also profiles the tab's dedicated workers and frames from other sites, while `heap_sampling` and `coverage` record the page alone. Service workers and shared workers, which every tab of a site can share, stay out of the tab's requests and captures.

`browser.heap_snapshot()` takes a heap snapshot, and `heap_diff` compares two, including DOM nodes that no document holds. The page freezes while the browser takes a snapshot. `browser.inspect(capture, query)` reads more of a capture, such as the callers of a function, what one long task did, or what keeps an object alive. Summaries name functions, constructors, and properties, and never quote text from the page. The files themselves hold everything the browser recorded, page text and memory included.

Chromium traces a whole browser at once. A profile records one trace at a time and refuses a second one, from any project, and one while you record in the DevTools **Performance** panel. A trace file can hold the work of the profile's other tabs, tabs you hold included, but never of another profile, and `browser.save()` copies it whole.

The browser keeps captures outside the project, readable only by you, up to 2 GiB per browser. It deletes each one a day after it started, and all of them when it restarts. Taking a tab over cancels its captures. `browser.save(capture, path)` copies one into the project, as for a download. **Captures** in the browser toolbar lists the project's captures with a download button, and **Open in DevTools** shows a trace in the DevTools panel.

## Filter lists

Filter lists block ads and trackers in Adblock Plus syntax. An entry is `easylist`, `easyprivacy`, the `http` or `https` URL of a list, or the absolute path of a list on the server's machine. The server downloads lists through the [network proxy](/docs/cli/#network-proxies) and refreshes them every 24 hours. A local list applies again once its file changes. Filters block what a page loads and hide the elements a list names, but never the page a tab navigates to. They apply to every tab of the profile, incognito ones too. Renders, such as `render.screenshot` and pages that `webfetch` renders, run outside them.

The shield next to the address bar counts the requests blocked on the page. Click it to list the latest 100, newest first. Each entry shows the address, the resource type, and the rule that blocked it, plus a copy button for the address. The entry also names the rule's list when the profile has one list, or when the filter engine kept the rule apart from others. The list clears when the tab loads another page.

A project's own profile uses `[browser] filter_lists` from the global `caudra.toml`, which is EasyList and EasyPrivacy unless you set it. `filter_lists = []` blocks nothing. A named profile starts with that list and keeps its own afterwards. Change it in the **Browser profile** picker or from a terminal:

```sh
caudra browser profile filters work --add easyprivacy --remove easylist
```

Changes apply to the next request. A hub held to the roots of [link limits](/docs/serve/nodes/#link-limits) takes only presets and URLs, because a list file can be any file on its machine.

## Extensions

A profile can load unpacked Manifest V3 extensions, each a directory on the server's machine that holds `manifest.json`. An extension can read and change every page that its profile opens, logged-in sites included, so load only extensions whose code you trust. Extensions never run in incognito tabs.

A project's own profile loads `[browser] extensions` from the global `caudra.toml`, and a project `caudra.toml` cannot set `[browser]`. A named profile starts with that list and keeps its own afterwards. Change it in the **Browser profile** picker or from a terminal:

```sh
caudra browser profile extensions work --add ~/src/my-extension/dist
```

A change restarts the profile's browser and reopens its tabs. A directory that no longer holds a usable manifest stays in the list with its error, and the browser starts without it.

Extensions need a full Chrome or Chromium build. `chrome-headless-shell` runs none. On Linux and macOS, the server loads each extension over its private DevTools pipe at every launch. On Windows, it passes `--load-extension`, which branded Chrome, Edge, and Brave ignore, so use Chromium or Chrome for Testing there. A path with a comma cannot load on Windows. Windows and macOS loading is untested. A hub held to the roots of link limits loads no extensions.

## Import cookies

To reuse a login from another browser, import its cookies into a profile while a server runs:

```sh
caudra browser profile cookies import work --from ~/.config/google-chrome/Default --domain github.com
```

`--from` takes a Chrome, Chromium, Edge, or Brave profile directory or its `Cookies` file, a Netscape `cookies.txt`, or a JSON export. Caudra reads a copy and never changes the source. Each `--domain` includes its subdomains, and only those domains import. The command shows how many cookies each domain has and asks before it imports each one, unless you pass `--yes`. A cookie counts toward the most specific domain you named, so if you name `example.com` and `app.example.com` and decline `app.example.com`, its cookies stay out. Without a profile name, the cookies go to the profile of the project in the current directory, or in `--project`. **Import cookies** in the **Browser profile** picker does the same from the web UI, where you pick the domains to import and the path is on the server's machine.

Chrome encrypts cookie values. On Linux, Caudra decrypts `v10` values with Chrome's fixed key and `v11` values with the key in the Secret Service. On macOS, it asks the Keychain for the browser's key, and macOS may ask you to allow that. The preview and the import each read the source, so macOS may ask twice. On Windows, it decrypts `v10` values with the key that Windows keeps for your account in the browser's `Local State` file. Chrome 127 and later encrypt cookies as app-bound `v20` values, which only the browser's elevated service can read. Caudra skips and counts those, so export them from the browser as `cookies.txt` or JSON and import that file. Close the browser first, because on Windows a running browser keeps its `Cookies` file locked. Expired cookies and values that cannot be decrypted are skipped and counted. A partitioned cookie keeps its partition. The copy Caudra reads is readable only by you, and the source must be a regular file or a link to one. Caudra never logs or reports a cookie value.

Imported cookies are live sessions. Every project that uses the profile, and the agent in it, acts as you on those sites.

## Browser limits

- Agent navigation opens any `http` or `https` URL, private and loopback addresses included. The `[web]` private-network settings apply only to [pages that `webfetch` renders](/docs/web-search/#pages-that-need-javascript).
- `observe` lists frames from other sites in `left_out.frames` and does not reach into them.
- A guard covers an element's value and nearby text, so on a page that updates often, `perform` may refuse as stale and ask for a fresh observation.
- Chromium does not slow the timers of hidden tabs, so a page in a tab nobody watches uses as much CPU as a shown one.
- Waiting runs, the reason a tab waits, and the session that waits for a tab live in memory and do not survive a restart.

## DOM view {#dom-view-experimental}

The DOM view shows a tab as a copy of its page rather than as video. A recorder in the server's Chromium sends the page's DOM. The server removes scripts, event handlers, and `javascript:` URLs from it, and the web UI rebuilds it in a sandboxed frame where no page script runs. The frame loads images, fonts, and stylesheets through the server, which fetches them the way the tab does, with the tab's cookies. Clicks, typing, scrolling, and touch go to the element in the page that they aim at. Browser tabs open in the DOM view, and the screencast is always available.

Choose **Screencast** under **View** in the browser menu to show tabs as video instead. **DOM view** switches back, and the page remembers the choice on this device. When the DOM view cannot show a tab, a notice says why, and that tab shows the screencast until you choose **DOM view** again.

The DOM view has these limits:

- Page scripts do not run in the copy. A menu that JavaScript opens on hover appears after a round trip to the browser.
- Canvas, WebGL, and embedded frames show as images that refresh 5 times a second. Clicks on them still reach the page.
- The first view of a page and each navigation take about half a second longer than in the screencast on a LAN.
- A page whose snapshot is larger than 8 MiB, a page that sends no snapshot within 5 seconds, and a document that is not HTML, such as a PDF, show in the screencast instead.
- A resource larger than 32 MiB does not load in the copy.
- A closed shadow root that a page created before the DOM view opened shows after the next reload. A closed declarative shadow root, `<template shadowrootmode="closed">`, never shows.

Scrolling the copy moves it at once, and the viewer then sends the new position to the page. Date, color, and select controls open your browser's own pickers, and the chosen value goes to the page. On a phone, tap a text field in the copy to open the keyboard. Typing, paste, and IME composition reach the page.

The frame and its resources are under `/f/<node>/` and need no device token. The frame URL holds a ticket that works once, within 30 seconds. Each resource URL holds the viewer's capability and the number of a URL that the copy uses. The capability is a random 128-bit ID that stops working when the viewer closes.
