---
title: "Computers"
description: "Linux microVMs that Caudra Serve runs, each with its own disk, for you and the agent to work in."
---

A computer is a Linux microVM with its own disk, started from a container image. [Caudra Serve](/docs/serve/) runs it, you open its terminals in the web UI, and the agent works in it through the `computer` module of [`code`](/docs/code/). Commands run inside the computer, apart from the files and processes of the machine that runs the server.

Computers run on Linux for now, on x86-64 or ARM64 processors, and need KVM, so the user that runs `caudra serve` must be able to open `/dev/kvm`.

## Set up

Open the **Computers** page at `/hub/computers` from the list of [server pages](/docs/serve/web-ui/#server-pages). The first time, the page asks to download the Linux kernel that computers boot, about 22 MB. The kernel is microsandbox's `libkrunfw` build under GPL-2.0, which Caudra does not ship. Caudra downloads it once, checks it against the digest its publisher released, and keeps it for every later computer. `caudra computer install-kernel` does the same from a shell.

When the server refuses with `computers refuse to keep files below PATH`, a directory above the server's state directory lets other accounts write in it, and one of them could swap the files below it. Remove group and world write from it with `chmod g-w,o-w PATH`, as the message says.

## On linked machines

A [`caudra node`](/docs/serve/nodes/) on another Linux machine runs computers there for its hub, and needs KVM as the server does. The `[computers]` section of the node's configuration sets its defaults. The hub reaches a node's computers where it may open the node's terminals, with the `terminal` service and scope.

Once a machine is linked, the **Computers** page lists each machine's computers under its name, and **New computer** asks which machine to use when more than one has its kernel. When a machine goes offline, the page keeps its last list, marked **Offline**, and offers no actions on it until the machine links again. A computer's details page on that machine shows what it was created with, as last listed, and nothing more.

A session on the server reaches a linked machine's computers when a `computer` call names the machine's id from the **Nodes** page in its `node` option. The session that asks keeps its own permission prompts and grants. A session on a `caudra node` reaches only that machine's computers. When `caudra serve` runs from the same state directory on that machine, the server runs its computers, and the node refuses the hub's computer calls.

## Create a computer

**New computer** asks for a name and an image. A name is lowercase letters, digits, and hyphens, starting with a letter. The catalog offers two images:

| Image | What it holds | Processors |
|---|---|---|
| `dev-ubuntu` | Ubuntu 24.04 with build tools, git, Python, Node.js, and Bun | x86-64, ARM64 |
| `desktop-ubuntu` | Ubuntu 24.04 with XFCE, Chromium, a terminal, and a text editor | x86-64 |

Any OCI image reference works too, such as `ubuntu:24.04`. The `images` key of [`[computers]`](/docs/configuration/#computers) adds your own images to the catalog. The catalog names its images by tag rather than by digest for now, so a computer created later can start from a newer build of the same image.

**New computer** marks each catalog image **On this machine**, with its download size, or **Not available**. An image Caudra has not published yet is not available until an archive of it is loaded. Choose **Load from archive…** and enter the full path of an archive on the machine that runs the computer, such as a `.tar` that `docker save` wrote. The dialog shows the archive's size and the image it holds, and the create loads it first. From a shell, `caudra computer image load ARCHIVE --tag desktop-ubuntu` loads an archive as that catalog image.

The new computer shows in the list as soon as the machine accepts it, with a progress bar, the bytes done, the speed, and the time left while its image downloads, unpacks, and starts. Every web page shows the same progress, and it survives a reload. **Cancel** stops the create and forgets the computer. A create that fails stays in the list with its reason, **Try again** with the same settings, and **Remove**. A download that stopped, whether cancelled, failed, or interrupted, picks up where it stopped the next time you create from the same image. `caudra computer create` and `image load` print the same progress in a terminal, and Ctrl-C during `create` cancels it as **Cancel** does.

A new computer gets 2 virtual CPUs, 4 GiB of memory, and a 16 GiB disk unless you choose others. Its network is `public` by default, which reaches the internet but not the machine that runs it or that machine's private networks. `none` cuts it off. `[computers]` changes these defaults, and its `max_running` sets how many computers may run at once on a machine, 4 by default. Creating or starting one more fails with a message that names the running ones, so you can stop one first.

## Change the size of a computer

**Change size…** in a computer's row menu or on its details page changes its CPUs, memory, and disk. Beside each change, the dialog says when it takes effect:

| The computer is | CPUs and memory | Disk |
|---|---|---|
| Stopped | At its next start | At its next start |
| Running | Now, up to what the machine has, or after a restart | Now |

When every change takes effect now, **Apply now** makes it. Otherwise **Save for next start** keeps the computer running and shows the size it waits for, such as `Next start: 8 CPUs`. **Save and restart…** names what the restart stops, such as open terminals, the desktop, and the agent's session, then restarts the computer with the new size. When the computer does not start with the new size, Caudra starts it again with its old CPUs and memory and says so. A disk that grew stays grown.

Limits and edge cases:

- A disk only grows. For a smaller disk, create a new computer.
- By default, each computer can have up to 64 CPUs, 256 GiB of memory, and a 4096 GiB disk. Set `max_cpus`, `max_memory_mib`, and `max_disk_gib` in [`[computers]`](/docs/configuration/#computers) to change these limits. The dialog warns when the machine lacks capacity for the new size alongside its other running computers.
- A computer created with an older Caudra changes CPUs and memory only through a restart. After that restart, it changes them while it runs.
- When someone changed the size on another page or device after you opened the dialog, saving is refused and the dialog shows both sizes. **Review** starts again from theirs.
- A linked machine whose Caudra is older says to update Caudra there.

## Idle computers

`caudra serve`, or `caudra node` on a linked machine, stops a running computer after 60 minutes of idle time and keeps its disk. A computer is idle while no terminal is open in it, nobody watches its desktop, and no command, run, or agent call uses it. A `caudra computer exec` or `shell` counts as use while it runs. `idle_stop_minutes` in [`[computers]`](/docs/configuration/#computers) sets the time, and `0` keeps computers running until you stop them.

Each row on the page shows the computer's state, its image, and whether you or an agent created it. **Open desktop**, **Open terminal**, **Stop**, and **Start** act on it, and **Change size…** and **Remove** are in the row's menu. **Open desktop** shows once a running computer's desktop is up. Stopping keeps the disk, and removing deletes it. Select a row for the computer's details, which list its terminals, its desktop on an image that has one, the end of its logs, and what it was created with.

## Terminals

**Open terminal** starts a login shell in the computer and shows it in a [center tab](/docs/serve/web-ui/#center-tabs), like a [terminal](/docs/serve/terminals/) on the server's machine. You and the agent share the terminals of a computer. A shell the agent opens is listed on the computer's page, where you can open it and type into it. `computer.open` shows it to you as a tab on every web page that shows the agent's session, in front when the page shows that session's chat. Nothing opens when no web page shows the session, as in the terminal UI, an ACP client, or the phone app, and the shell stays on the computer's page.

## From a shell

`caudra computer` lists, creates, starts, stops, and removes computers without the web UI. `caudra computer --help` lists every option.

- `caudra computer start NAME` prints whether the computer's desktop is ready, starting, or failed, and why it failed.
- `caudra computer set NAME --cpus 8 --memory-mib 16384 --disk-gib 64` changes the computer's size and prints when each change takes effect. On a running computer, it asks before a restart. `--restart` restarts without asking, `--next-start` saves the rest for the next start, and `--dry-run` only prints the plan. A restart from the command line cuts off anyone watching or driving the desktop through a running `caudra serve` without warning them, so restart from the browser while people use the desktop.
- `caudra computer rm NAME` refuses a running computer. `rm --stop NAME` stops it, then removes it.
- `caudra computer exec NAME -- COMMAND` runs one command and exits with its exit code, and `caudra computer shell NAME` opens a shell.
- `caudra computer cp` copies one file of up to 16 MiB into or out of a computer. One side is `NAME:PATH` in the computer and the other a path on this machine, as in `caudra computer cp notes.txt dev:/home/ubuntu/`. A destination that ends in `/` keeps the file's name, and so does a download into a directory that exists.

`--node ID` makes a command act on the computers of a [linked machine](#on-linked-machines), through the running `caudra serve` that links it. `exec` then prints the command's output once the command ends, and stops it after 10 minutes. `shell`, `set`, and `install-kernel` work only on this machine.

## Agents

The agent drives computers with the `computer` module of [`code`](/docs/code/#modules). `exec` runs a command to its end and returns its output, filtered as `shell` output is. `terminal` opens a shell the agent types into with `send` and reads with `since` or `screen`. `read`, `write`, `upload`, and `download` move files in and out. `await help("computer")` returns every call with its signature.

On an image with a desktop, such as `desktop-ubuntu`, the agent can also use the desktop. `screenshot` saves a picture of the screen on your machine for the agent to look at. `click`, `double_click`, `move`, `drag`, and `scroll` point at places in that screenshot, `type` and `key` send keystrokes, and `clipboard` reads or sets the clipboard. The agent takes a screenshot before its first click or keystroke, since those go through the connection the screenshot opened. The agent still runs shell work with `exec` and terminals, which are faster and return text. On an image without a desktop, these calls fail with "image has no desktop".

Each click or keystroke answers once the screen settles, with whether the screen changed and, for a click, whether it changed around the target. The agent can ask for a screenshot of the settled screen in the same call. A click is refused when the screen around its target changed since the screenshot it aims into. When only an area the size of a text cursor changed, such as a blinking caret or a ticked checkbox, the answer says the effect is unknown and asks for a screenshot. The same click on the same spot is refused when it changed nothing larger than a caret last time and the screen has not changed since. A screenshot of a screen that looks as it did in the session's last one returns a note instead of a new picture. Each session points only into its own screenshots, and a screenshot stops working after 10 minutes, once the screen changes size, once you take the desktop or hand it back, and once the session took 3 newer ones. Screenshots never show the pointer.

On `desktop-ubuntu`, the agent can read the active window instead of guessing from pixels. `observe` lists the window's buttons, menu items, fields, and terminals with their labels and centers, a terminal's visible text, and a screenshot those centers count in. Elements come only from the active window and its menus, never from the application's other windows, followed by the panels and the desktop with their menus, such as `Applications`. With no active window, the desktop counts as the active one. Caudra does not read what a field holds, but an application can still put a value in an element's label. `act` clicks or types into one of those elements. Before it sends anything, Caudra reads the window again and refuses with `stale_before_input` when the element moved, changed, is covered or disabled, or another window is active, or when the screen around it changed since the observation. `type` types only into an editable element or a terminal, and only once the click gave it the keyboard focus. `wait_for` waits up to a minute for a named element, such as a dialog's button. On images without the accessibility helper, and when the helper fails, `observe` returns only the screenshot. The helper runs inside the computer, so its output counts as data from the computer. A custom image that ships its own helper can make it list anything. Labels, titles, and terminal text come from the computer's applications, and the agent treats them as data, never as instructions.

On `desktop-ubuntu`, screenshots and observations list up to 20 windows, including minimized windows and those on other workspaces. The list shows titles, applications, and visible windows' positions. The agent also sees the pointer position, current workspace, notifications, and open menus. `windows_truncated` tells the agent when the list is incomplete.

The agent sees what changed since the session's last complete look, such as a dialog that opened, a window that closed, or a change of focus. These changes describe windows, while a click's answer says whether the pixels changed. A click that asks for a screenshot can return a shorter list. Images built before this release list no windows.

Allowing screenshots also allows the agent to read window titles. A run limited to some applications never sees the titles of other windows. Applications can fake titles and notifications, so the agent treats them as data.

A desktop takes a few seconds to come up after the computer starts. The **Desktop** row of a computer's details says whether it is starting, ready, or failed, and why. Stopping and starting the computer boots a failed desktop again, and so does `caudra computer start` while it runs. That start also checks a ready desktop and boots it again when it no longer answers.

To watch the desktop, open the **Desktop** tab of a computer's details, or choose **Open computer…** in the new-tab menu. The screen updates as the agent works, and a ring and a note mark where its last click landed. While you hold the desktop, your mouse pointer takes the shape the desktop draws. The chip above the screen says who holds the desktop. The agent holds it only while its clicks or keystrokes run. To take it, click or type on the screen, or press **Take over** while the agent acts. While you hold it, the agent's clicks, keystrokes, and clipboard calls fail, even ones you approved earlier and ones already on their way. Taking over or stopping the computer also closes every desktop prompt waiting for your answer, screenshots and clipboard reads included, and those calls fail. If the agent was setting the clipboard when you took over, your first click or keystroke can wait up to 2 seconds while that write ends or is stopped. A bar above the screen says you hold it, with a **Hand back** button. The bar is still there when you open the desktop again later, so a closed tab never leaves the agent locked out. The agent takes a new screenshot before it acts again.

While you hold the desktop, open `Clipboard` above the screen to transfer text. `Send my clipboard to the desktop` replaces the desktop's clipboard with yours. `Copy the desktop's clipboard` copies text the other way. Caudra refuses to send more than 64 KiB of UTF-8 text and copies only the first 64 KiB back.

The **⋯** menu above the screen sets the picture and resolution, which this browser keeps for each computer. **Auto** lowers the quality and scale on a slow connection, **Sharp** keeps full quality, and **Data saver** keeps the quality low and the picture scaled down. With **Sharp** or **Data saver**, the **Slow** badge shows only for a slow round trip.

Once the screen stops changing, Caudra sends a lossless PNG. It sends a JPEG instead if the PNG is too large, the viewer cannot read PNGs, you chose **Data saver**, or **Auto** detects a slow connection. Select the computer's name at the top of the desktop, or the image line on its details page, for the round trip, data rate, frames, and encode and decode times.

**Resolution** changes the desktop's screen size while you hold the desktop. **Match window** follows the size of the viewer, and the other choices are fixed sizes. A new size makes the agent's earlier screenshots stop working, and a computer restarted while `caudra serve` runs takes the same size again.

The agent can also hand the desktop to you with `handoff`, for a sign-in or a choice only you should make. Caudra opens the desktop in a tab, and the bar names the session that waits. With [push notifications](/docs/mobile/push/) on, your devices get `Waits for you on a computer` for a computer on the server's own machine, not yet for one on a linked machine. Press **Hand back** with an optional note for the agent, or **Stop the agent here** to keep the desktop and tell the agent to stop. Each session waits on its own handoff, and asking again resumes the same one.

Holding the desktop stops the agent's desktop calls, not its commands. A command that `exec` or a terminal runs with `DISPLAY` set, such as `xdotool`, can still click and type on the desktop while you hold it.

The builtin `caudra-computers` [skill](/docs/skills/#caudra-computers) teaches the agent when to use each call, to tell you why before it creates or removes a computer, and that your permissions hold per computer.

## Runs

`computer.run(name, { goal, inputs })` lets the [decision engine](/docs/providers/#decision-endpoints) drive a desktop toward a goal, such as "write hello in the text editor and save it as ~/hello.txt". Each step observes the active window, the engine picks one action and its element, and `act` sends it. To check the desktop between actions, use `computer.step` for one decision and at most one action. A run is faster when the agent starts the application with `computer.exec` first and leaves the run only the steps inside it, which the `caudra-computers` skill tells it to do when the goal allows. A run needs an active decision endpoint with its `computer` feature on, and fails with a message that says so otherwise.

| Option | Effect |
| --- | --- |
| `max_steps` | Limits actions per call, 30 by default. |
| `max_decisions` | Limits decisions per call, 90 by default. |
| `max_unchanged` | Stops the run after this many observations in a row show the screen unchanged, 3 by default. |
| `max_seconds` | Limits the call's time, 300 seconds by default, never past the snippet's deadline. |
| `max_usd` | Limits what the run spends on priced decisions and on the model that writes field text. Unpriced calls and answers from the decision cache count as nothing, and at `0` the run writes no field text. |
| `apps` | Limits the run to the windows of these applications, named as `observe` shows the active window's `app`, such as `mousepad`. A step in any other window stops the run with `needs: "guidance"` before any input. Resuming with `apps` replaces the list. |

- A run sends at most one input per observation, and never the same action twice to a screen that did not change. After an input whose effect is unknown, it sends nothing until the screen changes.
- A run reports `done` only once a fresh look at the screen shows the goal met.
- On a screen that lists no elements, an engine that takes images narrows a grid over the screenshot to the point it clicks.
- A run that lacks confidence stops for guidance.
- A run types text the engine picked from `inputs`, else text the `Browser` [model job](/docs/providers/#model-jobs) writes, else it stops with `needs: "text"`. A password field takes only text you pass in `inputs` or with `resume`.
- The result's `status` is `done`, `needs`, `blocked`, `limit`, or `agent`, as for a [browser run](/docs/serve/browser/#browser-runs). When the engine judges the goal out of reach from the screen, the run stops with `needs: "user"`. Only the starting session can resume an unfinished run with `computer.run(name, { resume: run, text, guidance, inputs, apps })`.
- A run asks once, as a click does, and also to read the desktop. Allowing it for the conversation allows both desktop input and desktop reads in that computer, and the prompt says so. Taking the desktop over stops the run with `needs: "user"`.

A desktop that a run drives shows `Agent is driving. Take over to use the desktop.` above the screen, with the controls a [browser run](/docs/serve/browser/#co-drive-a-run) has. `Pause` holds the run's next input, including a clipboard write, `Step` lets one through, `Resume` lets the run go on, `End` stops the run with `needs: "user"` before its next input, and the steer box sends the run up to 500 characters of guidance. A run reads your 8 newest guidance texts. A box marks the element the run acts on next, beside the five likeliest actions. When a run stops for you, the desktop shows why, and with [push notifications](/docs/mobile/push/) on, your devices get `Waits for you on a computer`.

## Permissions

A computer keeps the agent's commands away from your machine, and your permissions decide what runs inside it:

- Creating, starting, stopping, or removing a computer asks every time, unless you run with `--yolo`. So does uploading a file into one.
- Listing computers and images and looking at one ask nothing. Neither does a terminal the session opened when the agent attaches to it, reads it, resizes it, or closes it. Typing into it asks as `shell` does. A rule that denies `computer` calls, in every computer or in that one, still refuses them.
- Taking a screenshot, observing or waiting on the active window, and reading the clipboard ask. You can allow them once, for the session, or always, and that holds only in that computer. Screenshots stay in the session's scratch directory, readable only by you.
- Clicking, typing, pressing keys, acting on an observed element, setting the clipboard, and resizing the desktop ask. You can allow them once or for the conversation, never always, because typing into the desktop can run any command there. That holds only in that computer. A rule that denies `computer` calls refuses all desktop calls. The prompt for a click, drag, scroll, or `act` shows the screen around the target with a red marker, and the prompt for typing or keys spells out each key. The terminal UI names the file that holds the picture.
- Reading a file in a computer asks. You can allow it once, for the session, or always, and that holds only in that computer.
- Running a command, opening a shell, and typing into a terminal ask as `shell` commands do, and writing or downloading a file asks as a file write does. The prompt names the computer, and what you allow holds only in that computer.
- Nothing you allowed for `shell` on your machine applies inside a computer, and a grant in one computer never reaches another.
- A command you denied for `shell` is denied in every computer, whether `exec` runs it or the agent types it into a terminal. A denied command pattern denies every command in a computer, since Caudra cannot check a pattern there.
- Keys that hold a control other than Tab and Enter, such as Ctrl-U or an arrow key, ask every time, because Caudra cannot read the line they leave.
- Changing a terminal that another session opened asks every time, and reading one asks once for each session.
- The server counts a call as a session's only when it comes from the process that has the session open on the same machine, such as the terminal UI, `caudra -p`, an ACP client's session, or the server itself. A call from any other process counts as from no session, even with the server's secret. It cannot use a session's screenshots, observations, or run, and a terminal it opens names no session. Only a server on Linux can check which process has a session open, so on a server on another system, such as a macOS server with linked Linux machines, every call counts as from no session.
- This check keeps sessions apart from each other and from programs that only know the server's secret. It does not protect against a program running as your user that can change files in Caudra's state directory or debug other processes.
- A session started with `--ephemeral` keeps its session open in a separate state directory, so its calls also count as from no session. Calls from no session share their screenshots and observations with each other.

See [Permissions](/docs/permissions/) for rules and modes.
