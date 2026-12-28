---
title: "Built-in browser"
description: "The Chromium browser that Caudra Serve runs for its projects, shared by you and the agent."
---

Caudra Serve runs Chromium for its projects, and you and the agent share it. One browser runs per [profile](#browser-profiles), and each project uses one profile.

The `browser` module of the `code` tool opens tabs, lists a page's controls, clicks and types, reads a page as Markdown, runs JavaScript, and saves screenshots. It can also hand a goal to the [decision engine](#browser-runs), which drives the page step by step while you watch.

- A session in the server reaches the browser directly.
- A TUI session reaches the browser while a server runs for the same state directory, even when the TUI is linked to a hub. Otherwise the module says to start `caudra serve`.

## Browser tabs

Each page in a project's browser has a [center tab](/docs/serve/web-ui/#center-tabs) with its title, loading state, and an `Agent` label while the agent controls it.

| To open | Choose |
| --- | --- |
| A page in the session's project | `New tab` then `New browser tab`. Caudra adds the session directory as a project if needed. |
| A page with no session or project selected | `New browser tab in…` lists projects on every machine. |
| A local server | Pick a row on a blank page or under `Local ports` in the browser menu (`⋮`), or enter a URL. |
| A recent page | `Recent pages` below the server list shows the last 8 pages you viewed in this web browser for the project. |

On Linux and macOS, the list shows HTTP servers you run on the project's browser machine. Project and worktree servers come first, then other dev servers, then `Other HTTP ports`. The list refreshes automatically or when you choose `Refresh`. On other systems it stays empty.

- Selecting a project, its worktree, or `All projects` adds tabs for pages missing from all layouts.
- Tabs the agent opens appear immediately if you are viewing another page in the project. Otherwise they appear after a short delay.
- Titles update live. Back, forward, reload, and stop affect the visible page.
- Reloading the web UI reattaches tabs to pages still on the server. Hiding a tab or window leaves the browser running. Returning reconnects the viewer without replaying clicks or keystrokes.

### Toolbar and browser menu

The toolbar spans one row, or two in a narrow panel.

| Location | Controls |
| --- | --- |
| Toolbar | Address, `Grab`, `Screenshot`, `Console`, and the [tab owner](#take-over-and-hand-back) |
| Browser menu | `Add to session`, `View`, `Local ports`, `DevTools`, and `Take over` or `Hand back to agent` |
| Menu on panels up to 480 pixels wide | Also the `Screenshot` choices and `Console` |

`Grab` and `Screenshot` wait for the page to load. Hover over a dimmed control or press it to see why it is unavailable.

## Use a page in the viewer

Click the page to send it mouse and keyboard input. The pointer follows the page, for example a hand over a link.

| Task | Action |
| --- | --- |
| Select text | Drag, double-click a word, or triple-click a paragraph. |
| Copy | Press `Mod+C`. Over plain `http` from another device, only the page's own copy and paste events work. |
| Type | Paste text or use the keyboard, including IME composition. Touch reaches the page. In the screencast, `Keyboard` types into the focused field. |
| Release the keyboard | Press `Escape` twice. |
| Answer a dialog | Use the controls above the viewer for alerts, confirmations, prompts, and select menus. |
| Enter dates or colors | Type in the screencast, which omits browser pickers, or use the [DOM view](#dom-view). |

The viewer does not support file uploads.

## Downloads

Pages save downloads on the server. The toolbar button counts and lists the project's downloads since the server started. A notice above the page offers the same actions when a download finishes while you watch.

| Action | What it does |
| --- | --- |
| `Open` | Opens a finished download from the project's `Downloads` folder in the viewer for its type. |
| `Copy path` | Copies the server path of the file in `Files` under `Caudra` and `Downloads`. |
| `Download` | Saves the file to your device. |
| `Save to project` | Copies the file into a worktree at a path you pick, up to 8 MiB. |
| `Add to` followed by a session title | Attaches an image or text file to [that session](#add-to-session). |

Files appear under their download id with the suggested extension, such as `5c1d….pdf`. [Incognito downloads](#incognito-tabs) disappear from this folder when the context closes.

## Grab an element

`Grab` attaches a page element as a chip to the [selected session](#add-to-session).

1. Choose `Grab`. The page highlights the element under the pointer.
2. Click or tap the element. `Shift`-click keeps `Grab` active for more picks. `Escape` cancels.

The chip includes the selector, tag, size, position, visible text, nondefault styles, and up to 2,000 characters of HTML. It gives the model these source details when available:

- the code that created the element, with up to two of its callers
- up to five event listeners on the element, and the code each one runs
- up to five CSS rules that match the element, and the stylesheet line of each
- the line of the page's HTML that holds the element, when the element came from the HTML
- the component stack and source file from React, Vue, Svelte, Angular, or Astro in development, or from a `data-insp-path` or `data-v-inspector` attribute
- the seven lines of source around the most specific of these locations

The server reads each location through the page's source maps, so the chip names the file you edit, such as `src/components/card.tsx` or `src/styles.scss`, rather than the bundle. Neither the page nor your app needs anything installed.

- The code that creates elements is recorded only for pages on a development address: a `file:` URL, a one-word host name such as `localhost` or `box`, a `.localhost`, `.local`, or Tailscale `.ts.net` name, or a loopback, private, or Tailscale IP address.
- There is no record for elements a page created before the server attached to its tab. Reload the page to get one.
- In the screencast, `Grab` needs control of the tab. In the DOM view, picking sends the page no input, so `Grab` also works while the agent controls the tab.
- In the DOM view, right-click an element to add it or the selected text to the session, or to copy its text or the address of the link it is in.

## Take a screenshot

`Screenshot` opens a capture in the [image editor](/docs/serve/composer/#image-editor) without taking control from the agent in either view.

1. Choose `Visible page`, `Full page`, or `Select area`. For an area, drag a rectangle or press `Escape` to cancel.
2. Mark the image in the editor. Choose `Add` to attach it to the session's message box, or `Cancel` or `Escape` to discard it.

Each screenshot also adds a `Screenshot elements` chip. The chip lists up to 20 elements in the image with their selector, tag, role, text, and size and position in image pixels, plus the component and the source file and line of each element when the page has them.

- For a selected area, the chip also describes the element that best matches the area the way `Grab` does, so a box drawn around a card gives the model that card.
- The list of marks the model receives names the page element each mark points at or surrounds.
- Remove the chip like any other to send the image alone.

| Capture limit | What happens |
| --- | --- |
| Resolution | At most 2 pixels per CSS pixel and 4,096 pixels on the longest side. |
| `Full page` | Captures up to 4,096 CSS pixels of height. Pages sized to the window height may redraw. |
| File size | Above 4 MiB, the server sends JPEG instead of PNG. It refuses a JPEG over 4 MiB. |

## Console

`Console` in the toolbar counts the tab's errors and warnings. It opens a list below the page, or a sheet on a phone, of the tab's console messages and uncaught exceptions.

- Filter the list by level, clear it, or choose `Cite` to add a message to the session.
- The console keeps the newest 300 messages logged while the page's tab shows.
- Drag the sheet's header down to close it.
- Drag the edge above the console or DevTools to resize it, and the page remembers the size on this device.

## Add to session

`Add to session` in the browser menu sets the destination for `Grab`, `Screenshot`, `Cite`, and the DOM view's menu for this tab.

| Choice | Destination |
| --- | --- |
| Default | The open chat if it belongs to the project. Otherwise the [picker](/docs/serve/composer/#add-to-a-session) ranks sessions waiting for the tab, asking to act in it, or working in the project. |
| Suggested session or `Choose session…` | The session you select. Suggestions show the attachment count in each draft. Selecting a session adds nothing. |
| `New session in` followed by the project | A new session in that project. |

Adding an attachment leaves the page in front. The confirmation names the session and offers `Open chat`. While you view another tab, `Chat` counts attachments in the open draft.

## DevTools

`DevTools` in the browser menu opens the shown page's tools inside its tab. It needs a full Chrome or Chromium, because `chrome-headless-shell` ships without the DevTools frontend.

## Find or download a browser

The server checks for a browser in this order and uses the first match.

1. `[browser] executable` in the global `caudra.toml`
2. the `CAUDRA_BROWSER`, `CHROME_PATH`, and `BROWSER_EXECUTABLE` variables
3. Chrome, Chromium, Edge, or Brave on `PATH` or in their usual install directories
4. a Chrome for Testing or Playwright download

A project `caudra.toml` cannot set `[browser]`.

When the server finds no browser, opening a browser tab starts a download of full Chrome for Testing, which has DevTools. The download is 100 to 200 MB, depending on platform and version, and the tab shows its progress.

- If the download fails, `Download browser` tries again, and `Download options` picks the smaller headless shell instead. Agents whose space [limits websites](/docs/spaces/computers/#browser-profiles-of-a-space) cannot use the headless shell.
- `Download options` also says why the server found no browser.
- The server downloads Chrome for Testing only when a signed-in browser sends `POST /api/n/self/browser/install` with `"consent": true`. The agent and the server secret cannot start a download.

### Chromium sandbox

The browser runs inside Chromium's sandbox. On Linux, Chromium refuses to start in either case:

- Caudra runs as root.
- The system forbids unprivileged user namespaces, as AppArmor does on Ubuntu 23.10 and later and many containers do.

Agent calls, `render.screenshot`, and browser tabs report the cause and fix. Setting `allow_unsandboxed = true` under `[browser]` in the global `caudra.toml` disables the sandbox. A page that exploits Chromium then has the server user's rights. Browser tabs show a warning with the cause.

### WebGL

The global `[browser] webgl` setting in `caudra.toml` chooses what renders WebGL, which 3D pages need. Restart the server after you change it.

| Setting | What renders WebGL |
| --- | --- |
| `auto` (default) | The GPU. Pages get no WebGL when Chromium cannot use one. |
| `software` | SwiftShader, Chromium's renderer on the CPU. It works without a GPU, but 3D pages are slow and can stop answering for seconds. |
| `off` | Nothing. The browser leaves the GPU alone. |

Chromium [advises against SwiftShader](https://chromium.googlesource.com/chromium/src/+/main/docs/gpu/swiftshader.md) for untrusted pages, because it runs generated code in the GPU process. Choose `software` only when you trust every page that you and the agent open.

`browser.status()` returns `webgl: { mode, renderer }` while the browser runs. `mode` is `hardware`, `software`, or `off`, and `renderer` names the graphics driver, or is `null` when `mode` is `off`.

If `mode` is `off` on a Linux machine with a GPU, check that:

- The server's user can open the GPU's devices, `/dev/dri/renderD*` and, for NVIDIA, `/dev/nvidia*`.
- `libEGL.so.1` is installed. Containers often lack it. On Debian and Ubuntu, the package is `libegl1`.

With `auto`, the browser uses GPU memory until it stops. On an NVIDIA RTX 4090, one blank page took about 110 MiB, and eight tabs that each drew WebGL in a 1280x800 window took about 720 MiB. Set `off` when other work needs that memory.

### User agent

The global `[browser] user_agent` setting in `caudra.toml` applies to tabs, their workers, and pages `webfetch` loads in the browser.

| Setting | What sites receive |
| --- | --- |
| Default | The browser's user agent and client hints with `HeadlessChrome` changed to `Chrome`, since many sites refuse headless browsers. |
| Custom | Your exact value without client hints. |

## Agent access to the browser

A profile's browser starts when a project first opens a viewer or makes a browser call. It stops after 5 minutes without a viewer or agent call.

- The agent may open `http`, `https`, `data:`, and `about:blank` URLs only.
- Page text, titles, and console lines reach the model marked as untrusted.
- `browser.screenshot` needs a `path`, and a relative one starts at the session's directory. Caudra writes the PNG there and returns the path, the size, and what an op [at a point](#act-at-a-point) needs.

Browser calls ask for [approval](/docs/permissions/) by kind:

| Asks like | Calls |
| --- | --- |
| a read | `status`, `observe`, `read`, `console`, `network`, `wait_for` |
| an edit | `open`, `navigate`, `perform`, `evaluate`, `dialog`, `run`, `step`, `handoff` |
| a write of the file it saves | `screenshot`, `save` |
| a read of each file it sends | an [upload](#browser-uploads) |

In [Auto mode](/docs/permissions/auto-mode/), `screenshot` and `save` write in the project and in the [scratch directory](/docs/configuration/#directory-layout) without asking. A rule that allows the `browser` tool lets them write anywhere. Caudra still asks before they write a protected file such as `.env` or a file in `.git`.

### Tab ids

Tab ids read like `tab_github-pulls`. `browser.open(url, { name: "docs login" })` opens `tab_docs-login`.

- Without a name, the id comes from the page's site and path, and a [run](#browser-runs) names its new tab after its goal.
- Tabs you open and popups get three random words, such as `tab_brave-quiet-otter`.
- A second tab with the same name gets `-2`. No id repeats while the server runs, even after its tab closes.
- A tab reopened after a crash keeps its id.

## Browser profiles

A profile keeps cookies, logins, history, and downloads. Each project starts with a profile of its own, named `project-<id>`. A named profile can serve several projects, which then share its logins while each project keeps its own tabs.

Name a profile with 1 to 64 lowercase letters, digits, `-`, and `_`, starting with a letter or digit.

Use `Browser profile` in the toolbar to list, create, or switch profiles. Switching closes the project's tabs and stops the old browser without deleting its cookies.

`New profile…` creates a named profile in the [open space](/docs/spaces/computers/#browser-profiles-of-a-space). If you chose `All spaces`, select `Space` in the form. A profile you create from the command line belongs to `General`.

With a server running, you can also use the CLI:

```sh
caudra browser profile list
caudra browser profile create work
caudra browser profile use work --project ~/src/shop
caudra browser profile use            # back to the project's own profile
caudra browser profile delete work    # deletes its cookies, history, and downloads
```

The agent opens a tab in a named profile with `browser.open(url, { profile: "work" })`, and `browser.status()` names the project's profile and lists the named ones. Agents of a [space](/docs/spaces/computers/#browser-profiles-of-a-space) see only its own named profiles and those shared with it.

- A second Caudra process cannot run or delete a profile that one process uses.
- The state directory must sit on a file system with file locks. On one without them, the browser refuses to start.

## Running browsers

Caudra runs one browser per [profile](#browser-profiles), so projects that share a named profile share its browser. A browser stops by itself after five minutes without use, but not while a `Browser` tab shows it.

`Running browsers…` in the browser menu lists every browser Caudra runs on the machine, with its projects, open tabs, and memory. `Stop` ends one. From a shell on that machine:

```sh
caudra browser list
caudra browser stop work                # the profile name that list prints
caudra browser stop --all
```

- Stopping closes every tab in the browser, including tabs a session is using. Cookies and logins stay, but incognito tabs lose theirs.
- The next browser call or `Browser` tab that needs the profile starts its browser again.
- Memory is shown on Linux only.
- The list leaves out browsers that Caudra did not start itself, such as those of a Playwright test run.

## Incognito tabs

`New incognito tab` in the browser menu, or `browser.open(url, { incognito: true })`, opens a tab in a throwaway browser context. The tab sees none of the profile's cookies or storage, and what it stores goes when its last page closes.

- A popup keeps the context open after its opener closes.
- Closing the last page deletes the context's downloads.
- [Filter lists](#filter-lists) apply to incognito tabs, and [extensions](#extensions) never run in them.
- After a browser crash, the server reopens only the tabs of the profile itself.

## Observe, act, and read {#browser-observe-act-and-read}

The agent works on a page in three steps: `observe` lists what it can act on, `perform` acts, and `read` returns what the page says.

### Observe a page

`browser.observe()` lists the elements of a page that the agent can act on, through open shadow roots and [embedded frames](#act-in-an-embedded-frame). Each element has an `id` such as `e12` and a `guard`, with its role, label, value, state, position, and the ops it takes.

- `observe` also returns the text in view, within a budget, and says what it left out.
- Password and one-time code fields carry no value.
- With `marks: true`, `observe` saves a screenshot with a numbered box on each element in view, and `crops` saves images of chosen elements.

### Perform an op

`browser.perform(op, { element, guard })` acts on a target from the latest [observation](#observe-a-page).

| Op | Behavior |
| --- | --- |
| `click` | If another element covers the target, the click fails and names that element. |
| `type` | Replaces the field's contents, including in rich text editors. |
| `press` | Sends a key or combination such as `Control+A` or `ControlOrMeta+A`. `ControlOrMeta` means `Command` on macOS. |
| `select`, `scroll_up`, `scroll_down`, `wait` | Selects an option, scrolls the page, or waits. |
| `drag` | Holds the left button down from one [point](#act-at-a-point) to another. |

- A changed or missing element or a page reload invalidates the target. Observe again.
- Instead of `element` and `guard`, pass `{ label, role }`. An exact label takes precedence over a prefix. Matches include elements omitted from the observation.
- Zero or multiple matches return candidates without acting. Labels cannot target a page too large to scan in full.

Once the page settles, `perform` reports navigation, dialogs, new tabs, downloads, and up to 20 changed, added, or removed elements.

### Act in an embedded frame

`browser.observe()` also reads frames from other sites, such as a planner, a payment form, or a consent dialog that a page embeds. Elements in frame `f1` have ids such as `f1e3`. Every op, label, and upload works on them as on the page.

- `frames` lists the `id`, `url`, and `origin` of each frame the agent read. The text of a frame follows a line `[frame f1 https://origin]`.
- An observation reads up to 16 frames of at least 24 by 24 pixels. Frames in view come first, then the largest. `left_out.frames` lists the origins of the others.
- If the agent's space [limits websites](/docs/spaces/limits/#limit-websites), it neither reads nor acts in a frame from a blocked website.
- The agent never reads or clicks inside a captcha. `challenge: "captcha"` reports it, and the agent [hands the tab to you](#take-over-and-hand-back).
- When a frame loads another document, its ids stop working. Observe again.
- `browser.evaluate(expression, { frame: "f1" })` runs JavaScript in that frame.
- `read` and `wait_for` cover the page without its frames from other sites. Use `observe` for those.

### Act at a point

`browser.perform(op, { at: [x, y], guard })` acts at a point of the viewport. Use it for what `observe` lists no element for, such as a canvas, a map, or a drawing.

| Op | Behavior at a point |
| --- | --- |
| `click` | Clicks the point. |
| `scroll_up`, `scroll_down` | Turns the mouse wheel there by `value` pixels, 100 by default. Many canvases zoom with it. |
| `drag` | Presses at `at`, moves in steps to `to`, and releases. |

- Points count in CSS pixels from the top left of the viewport, as `bbox` does.
- `guard` is the `view_guard` from the `observe` or `screenshot` the agent read the point from. `perform` refuses when the page has navigated, scrolled, or changed its size since then.
- A screenshot can have more pixels than the viewport. `viewport` in its answer gives the CSS size to scale a point to.
- An approval of an op at a point outlines the point, or the area of the drag. If the page scrolls or changes its size before you approve, the op does not run, and the agent has to ask again.

### Wait for a page

`browser.navigate` and `browser.open` take `wait_for: { text, selector, url, timeout_ms }` and wait after the load until the page shows it. `waited.met` says whether it did, and `browser.wait_for` answers `met: false` when its time runs out.

- A wait takes one of `text`, `selector`, and `url`.
- A selector the page cannot parse fails the call.
- `browser.wait_for` keeps waiting while the page is too busy to answer. If its time runs out on such a page, it also returns `busy: { error, frames }`, where `frames` lists the functions the page is in.
- A dialog ends the wait with the dialog. When the page asks before it unloads, or opens another dialog, `navigate` returns the dialog at once. The agent then answers it or leaves it to you.

### Read a page or a download

`browser.read()` returns the rendered page as Markdown or text, including pages behind a login and pages rendered by JavaScript.

| Argument or result | Meaning |
| --- | --- |
| `selector` | Read only the first matching element. |
| `low_signal: true` | Little readable text. Use `observe` instead. |
| `browser.read({ download })` | Read a finished download by suggested file type. PDFs return text within `webfetch` limits. CSV, JSON, text, and Markdown return unchanged up to 6 MiB. |
| `browser.save(download, path)` | Copy a finished download into the project with the same write approval as a screenshot. |

The agent never sees the original server path outside the project. Download lists from `status` and `perform` mention `save` and `read`.

## Browser uploads

`browser.upload(files, { selector })` attaches local files to an input and triggers the same events as a manual selection. Attaching files alone does not send them, but the page can upload them anywhere.

- Name the input with `element` and `guard`, with `label`, or with a CSS `selector`, which also finds an input that the page hides.
- When a button opens a file dialog, the agent clicks it with `perform`, then calls `upload` without naming an input to answer the dialog.
- An input without `multiple` takes one file, and one upload takes at most 16 MiB.
- The answer lists the name and size of each file the input holds.
- Each file needs read approval even inside the project. File read deny rules apply.
- If the agent cannot reach an input or dialog, it uses `handoff` to ask you to pick the file.

## Browser runs

`browser.run(goal, { url, inputs })` lets the decision engine drive a tab toward a goal. To check the page between actions, use `browser.step` for one decision and at most one action.

| Option | Effect |
| --- | --- |
| `max_steps` | Limits actions per call, 60 by default. |
| `max_decisions` | Limits decisions per call, 120 by default. |
| `allowed_origins` | Stops the run before the engine sees a page outside these origins. The run neither reads nor acts in an embedded frame from another origin, but a page image for the engine can still show it. |

The result reports `status`. A run that lacks confidence stops for guidance.

| Status | Meaning |
|--------|---------|
| `done` | The page shows the goal met. |
| `needs` | The run waits for `text` for a field, `guidance`, or the `user`, such as for a dialog or a pause. |
| `waiting` | You hold the tab, because you took it over or the run met a human check such as a captcha. The session waits for you to [hand it back](#take-over-and-hand-back). |
| `blocked` | The run cannot go on, and `reason` says why. |
| `limit` | The call used its steps or decisions. |
| `agent` | No engine drives the run, and `observation` holds the page for the agent to drive with `observe` and `perform`. |

### Resume a run

Only the starting session can resume an unfinished run with `browser.run({ resume: run, text, guidance, inputs })`.

- A goal such as "Sign in to staging" gives the run an id like `brn_sign-in-staging`. Duplicates get `-2`. Ids stay unique until restart.
- Cancelling a call stops the run on its tab without losing the run.
- Up to 32 runs can wait, 8 per session. The least recently used expire first. Restarting the process loses them. Runs outside sessions cannot resume.
- `steps` lists actions, confidence, and the source of typed text without the text itself.

### Choose the driver

The global `[browser] driver` in `caudra.toml` sets the default for runs that omit `driver`.

| Driver | Who picks each step |
|--------|---------------------|
| `auto` | The decision engine while an endpoint is active and its `browser` feature is on, else the calling agent. This is the default. |
| `decisions` | The decision engine. A run fails when no endpoint is active or its `browser` feature is off. |
| `agent` | The calling agent. The run returns `status: "agent"` at once. |

### What the decision engine receives

The decision engine receives page details with each request.

| Data | What the engine sees |
| --- | --- |
| Text | Goal, guidance, recent steps, page URL and title, and a table of elements. Caudra redacts secrets. |
| `inputs` | Names only. Once typed, values can appear in the field row and screenshot on the next step, except in password or one-time code fields. |
| Screenshot | The unredacted viewport with numbered boxes around elements if the endpoint accepts images. Set `images: "off"` to omit it. |

See [Decision engine advice](/docs/permissions/auto-mode/#decision-engine-advice) for the endpoints that receive these requests and how to turn them off.

### Text for a field

A browser run uses the first available source for each field.

1. The `inputs` value the engine selects.
2. The `Browser` [model job](/docs/providers/#model-jobs), which defaults to `Fast`. Its provider receives the goal, guidance, field label, and nearby text to write the value.
3. The calling agent. The run stops with `needs: "text"` and names the field.

- A password or one-time code field takes only text that the caller passed in `inputs` or with `resume`.
- An input typed into one field goes into no other field.
- Text passed with `resume` goes once into the field the run stopped on, and only while the same page shows it.
- A run takes at most 32 `inputs`, each named in at most 64 characters.

## Co-drive a run

A tab that a run drives shows `Agent is driving. Take over to use the page.` above the page. To guide the run and leave the tab to it, use the controls. [Taking the tab over](#take-over-and-hand-back) instead ends the run's call with `status: "waiting"`.

| Control | Effect |
| --- | --- |
| `Pause` | Stops the run before its next action. |
| `Step` | Lets one action through. |
| `Resume` | Lets the run go on. |
| Steer box | Sends the run up to 500 characters that join its goal as guidance. When the engine cannot act on what you said, the run stops for guidance and quotes your words. |

- Over the page, a box marks the element that the run acts on next, and a list shows the five likeliest actions with their probabilities.
- One run drives a tab at a time. Another run cannot start on the tab until the first ends or waits for you, and only the run that drives the tab reads what you steer it with.
- A paused run waits up to 30 seconds per call for you to resume it. It then returns `needs: "user"`.
- When a run stops for you, the tab shows why with `Resume` until the agent resumes it. With [push notifications](/docs/mobile/push/) on, your devices get `Waits for you in the browser`.

## Take over and hand back

The toolbar chip shows who controls a tab. While you control it, the agent cannot read it or act on it.

```mermaid
stateDiagram-v2
  state "Agent" as agent
  state "You" as you
  state "Free" as free
  [*] --> agent : agent opens a tab
  agent --> you : take over or handoff
  free --> you : your input or the chip
  free --> agent : agent claims the tab
  you --> agent : Hand back, a session waits
  you --> free : Hand back, no session waits
```

Press `Agent` or `Free` to take control. Press `You` or choose `Hand back to agent` in the browser menu to return control. The tab stays yours until you release it.

### Take a tab from the agent

Watching leaves the agent in control. A click, tap, keystroke, or paste on an agent-controlled tab stops at a bar above the page:

`The agent is driving this tab, so the page ignored that. Take over to use it yourself.`

- Choose `Take over` or `Keep watching`. You can also take over from the browser menu or by navigating from the toolbar.
- Scrolling, swiping, arrow and page keys, shortcuts, and panel resizing leave the page unchanged without prompting.
- Input on a `Free` tab makes it yours.

Your first input waits for an agent action in progress. If Caudra drops that input, the tab stays yours.

| Cause | Message |
| --- | --- |
| The action still runs after about 10 seconds | `The agent's action is still running. Try again in a moment.` |
| You answered a dialog or the document changed while input waited | `The page changed before your input reached it. Try again` |

Until you hand back the tab, new agent calls on it fail and calls in progress return no page data. `status` hides its address, title, and icon. The agent never sees downloads started under your control.

### The session waits for the tab

When you take over an agent-controlled tab, the last session to use it waits for you. Its next call on the tab fails and tells it to end its turn. Caudra wakes the session when you finish.

- While it waits, the session cannot open another tab for the same work.
- Other sessions are told to use another tab, and a caller outside any session is told to ask you for it.
- A subagent's wait wakes the main agent.

For a login, 2FA code, or captcha, the agent can give you control with `browser.handoff(reason, { tab })`. Runs also hand over tabs at human checks. With push notifications on, your devices get `Waits for you in the browser`.

### Hand the tab back

The banner above the page identifies the waiting session. It says `You're driving. The agent is waiting for this tab.` or, for a handoff, `The agent asks:` followed by the reason. The session title replaces `The agent` when available.

| Control | Result |
| --- | --- |
| `Hand back` | Starts a new turn in the waiting session and returns control to the agent. To explain what you did, enter a note of up to 500 characters first. |
| `Stop the agent here` | Keeps the tab yours and tells the session to stop using it. |

The agent learns whether the page changed and sees the current origin and title, without a record of what you typed. It observes the page before acting again and resumes a waiting run with `browser.run({ resume })`.

A wait can also end without `Hand back`:

- When the tab closes or the browser stops, the session hears that the tab closed.
- When you cancel the wait in the session, or the session closes while it waits, the tab stays yours and the banner names no waiting session. The session may open tabs again, and `Hand back` only frees the tab.
- A session in a terminal that cannot reach the server for about 30 seconds stops waiting and hears why.

## Approve an action

You can ask the agent to seek approval before sending, buying, posting, or deleting. A banner above the page names the session, reason, and action, such as `Click "Send"`. The agent cannot read or act on the tab until you answer.

- Long text ends in `…` where the banner cuts it short.
- The banner never shows what the agent types into a password field, or a key that types a character there.
- An outline marks the element where it was when the agent asked.

| Answer | Effect |
| --- | --- |
| `Approve` | Runs the action as the agent's. When the element changed or left the page since the agent asked, or the page reloaded, the action does not run, and the agent hears why. |
| `Reject` | Tells the agent no. Type up to 500 characters in the note field first to say why. |
| `I'll do it` | Makes the tab yours, and the agent waits for you to [hand it back](#take-over-and-hand-back). |

- Taking the tab over also ends the approval without running the action.
- When you answer after the agent's call has ended, your answer starts a new turn in the session.
- Closing the tab, cancelling the call or the wait in the session, or closing the session ends the approval. An action you approved that has not started never runs.
- Other sessions' `browser.status()` lists the tab as `awaiting_approval`, without its page or the action.
- With [push notifications](/docs/mobile/push/) on, your devices get `Waits for you in the browser`.

## Inspect network and performance

The agent can debug its tabs the way you would in Chrome's DevTools. Answers come back as short summaries, with functions and elements named in the project's source files when the page ships source maps.

### Network requests

`browser.network()` lists the requests of a tab's page, its dedicated workers, and its frames from other sites, one row per redirect hop, with status, timing, size, and cache use. A summary names failures, the slowest requests, repeated requests, and the ones that block rendering.

- `browser.request(id, { body: true })` adds the headers, the timing breakdown, the script that started the request, and the response body.
- `browser.har()` writes the requests as a HAR file.
- The answers mask tokens, cookies, authorization headers, and sign-in bodies as `<redacted, N chars>`. When the task needs a secret itself, the agent passes `reveal` with its reason, and the browser panel asks you to approve, as for [an action](#approve-an-action).
- The agent never sees requests made while you held the tab.

### Emulation and routes

The agent can simulate slow or failing services on a browser tab.

| Call | Effect | When it ends |
| --- | --- | --- |
| `browser.emulate()` | Slow the network or CPU, go offline, or disable caching. CPU throttling can affect other tabs too. | You take over, the agent hands you the tab, or the tab closes. |
| `browser.route({ url })` | Block, answer, or delay requests to `url`. [Filter lists](#filter-lists) still block matching requests. | You or the agent remove the route, it answers the specified number of requests, or the tab closes. Routes survive takeover. |

Open the toolbar badge to clear emulation or routes without taking control.

### Captures

`browser.measure({ reload: true })` records a reload and returns web vitals, the work the load cost, and its requests. For longer work, the agent starts a capture with `capture_start` and stops it with `capture_stop`:

| Kind | Records | Summary |
|------|---------|---------|
| `cpu` | A CPU profile | The functions with the most time, split into project code, libraries, and garbage collection |
| `trace` | A DevTools performance trace | Long tasks, forced layouts, LCP, layout shifts, and the main thread's time |
| `heap_sampling` | Allocations | The functions that allocated the most memory still alive |
| `coverage` | JavaScript and CSS use | Used and unused bytes per script and stylesheet |

- A `cpu` capture also profiles the tab's dedicated workers and frames from other sites. `heap_sampling` and `coverage` record the page alone.
- Service workers and shared workers, which every tab of a site can share, stay out of the tab's requests and captures.
- `browser.heap_snapshot()` takes a heap snapshot, and `heap_diff` compares two, including DOM nodes that no document holds. The page freezes while the browser takes a snapshot.
- `browser.inspect(capture, query)` reads more of a capture, such as the callers of a function, what one long task did, or what keeps an object alive.
- Summaries name functions, constructors, and properties, and never quote text from the page. The files themselves hold everything the browser recorded, page text and memory included.

#### Stuck pages

A page whose script never returns answers nothing else. Most browser calls that wait on such a page fail after about 6 seconds, and the error names the functions the script is in, mapped through source maps. When layout, garbage collection, or a native call blocks the page instead, the error says that and names no functions.

- `browser.wait_for` keeps waiting, for up to 60 seconds, so use it when a heavy page needs time to load.
- A `cpu` capture and `measure` still record a stuck page. Caudra pauses the page in the debugger while the profiler starts and stops. `measure` then returns its captures with a `busy` field instead of an error.
- `browser.stop_script({ tab })` ends the script the page runs and returns whether the page answers again. The page stays loaded.
- Caudra does not pause a page for a `trace` capture, so a trace may hold nothing from a stuck main thread.
- Caudra never resumes a page you paused in DevTools.

To pause a stuck page, Caudra turns on the debugger in every tab it opens. Breakpoints stay off, so a `debugger` statement never pauses the page. As with open DevTools, the debugger keeps up to 16 MiB of each tab's scripts in memory.

Trace limits apply across projects:

- Each profile allows one trace at a time, including recordings in the DevTools `Performance` panel.
- A trace can include other tabs in the same profile, even those you control. `browser.save()` copies the entire trace.

The browser keeps captures outside the project, readable only by you, up to 2 GiB per browser.

- The browser deletes each capture a day after it started, and all of them when the browser restarts.
- Taking a tab over cancels its captures.
- `browser.save(capture, path)` copies a capture into the project, as for a download.
- `Captures` in the browser toolbar lists the project's captures with a download button, and `Open in DevTools` shows a trace in the DevTools panel.

## Filter lists

Filter lists block ads and trackers in Adblock Plus syntax. An entry is `easylist`, `easyprivacy`, the `http` or `https` URL of a list, or the absolute path of a list on the server's machine.

- Remote lists refresh automatically through the [network proxy](/docs/cli/#network-proxies). Local lists update when their files change.
- Filters block page resources and hide matching elements. They never block navigation itself.
- Filters cover all profile tabs, including incognito tabs. They exclude `render.screenshot` and pages rendered by `webfetch`.

The shield beside the address counts blocked requests. Click it for the latest 100, newest first. Each row shows the address, a copy button, resource type, blocking rule, and source list when known. Navigation clears the list.

| Profile | Filter settings |
| --- | --- |
| Project default | Global `[browser] filter_lists` in `caudra.toml`, initially EasyList and EasyPrivacy. `filter_lists = []` disables blocking. |
| Named | Starts with the global lists. Change its own lists in `Browser profile` or with the CLI. |

```sh
caudra browser profile filters work --add easyprivacy --remove easylist
```

Changes apply to the next request. A hub restricted to roots by [link limits](/docs/serve/nodes/#link-limits) accepts only presets and URLs.

## Extensions

A profile can load unpacked Manifest V3 extensions from directories containing `manifest.json` on the server. Load only trusted extensions. They can read and change logged-in pages, but never run in incognito tabs.

- Project profiles use `[browser] extensions` in the global `caudra.toml`.
- Named profiles inherit the initial list. Edit their lists in `Browser profile` or with the CLI:

```sh
caudra browser profile extensions work --add ~/src/my-extension/dist
```

- A change restarts the profile's browser and reopens its tabs.
- A directory that no longer holds a usable manifest stays in the list with its error, and the browser starts without it.
- Extensions need a full Chrome or Chromium build. `chrome-headless-shell` runs none.
- On Windows, branded Chrome, Edge, and Brave ignore extensions that Caudra loads, so use Chromium or Chrome for Testing there. A path with a comma cannot load on Windows.
- Loading on Windows and macOS is untested.
- A hub held to the roots of link limits loads no extensions.

## Import cookies

To reuse a login from another browser, import its cookies into a profile while a server runs:

```sh
caudra browser profile cookies import work --from ~/.config/google-chrome/Default --domain github.com
```

`--from` takes a Chrome, Chromium, Edge, or Brave profile directory or its `Cookies` file, a Netscape `cookies.txt`, or a JSON export. Caudra reads a copy and never changes the source.

- Each `--domain` includes its subdomains, and only those domains import.
- The command shows how many cookies each domain has and asks before it imports each one, unless you pass `--yes`.
- A cookie counts toward the most specific domain you named. If you name `example.com` and `app.example.com` and decline `app.example.com`, its cookies stay out.
- Without a profile name, the cookies go to the profile of the project in the current directory, or in `--project`.
- `Import cookies` in the `Browser profile` picker does the same from the web UI, where you pick the domains to import and the path is on the server's machine.

Imported cookies are live sessions. Every project that uses the profile, and the agent in it, acts as you on those sites.

### Encrypted cookies

Caudra can import encrypted Chrome cookies when it has access to the browser's key.

| Platform | Requirements |
| --- | --- |
| Linux | Some cookies require access to the Secret Service. Others need no key from you. |
| macOS | Allow Keychain access if prompted. You may see separate prompts for preview and import. |
| Windows | Use your Windows account and close the browser to unlock `Cookies`. For app-bound cookies in Chrome 127 and later, export `cookies.txt` or JSON and import that file instead. |

- Expired cookies and values that cannot be decrypted are skipped and counted.
- A partitioned cookie keeps its partition.
- The source must be a regular file or a link to one. The copy Caudra reads is readable only by you.
- Caudra never logs or reports a cookie value.

## Browser limits

The built-in browser has these limits:

- Agent navigation opens any `http` or `https` URL, private and loopback addresses included. The `[web]` private-network settings apply only to [pages that `webfetch` renders](/docs/web-search/#pages-that-need-javascript).
- In a same-origin frame with a CSS transform, such as `scale()`, element positions are off, and clicks can miss.
- Ops at a point have no double click, right click, or modifier keys.
- A guard covers an element's value and nearby text, so on a page that updates often, `perform` may refuse as stale and ask for a fresh observation.
- Hidden tabs can use as much CPU as visible tabs.
- Restarting the server ends all waits for tabs and clears their reasons and [waiting runs](#resume-a-run).
- The built-in browser is untested on Windows.

## DOM view

Browser tabs open in `DOM view`, an interactive copy of the page. Under `View` in the browser menu, choose `Screencast` for video or `DOM view` to switch back. Caudra remembers the choice on this device.

- Clicks, typing, scrolling, and touch reach the original page. Scrolling moves the copy immediately.
- Date, color, and select controls use your browser's pickers.
- On a phone, tap a text field for the keyboard. Paste and IME composition work too.
- Page scripts never run in the copy. Images, fonts, and stylesheets load with the tab's cookies.

| DOM view limit | What you see |
| --- | --- |
| Navigation and scripted hover menus | Pages and menus can appear later than in the screencast. |
| Canvas, WebGL, and embedded frames | Periodically updated images that still accept clicks. |
| Non-HTML documents such as PDFs, or a page copy over 8 MiB or unavailable within 5 seconds | A notice explains the switch to `Screencast`. The tab stays there until you choose `DOM view` again. |
| Resources over 32 MiB | Missing from the copy. |
| Closed shadow roots created before you opened the view | Visible after reload. Closed declarative roots (`<template shadowrootmode="closed">`) never appear. |
