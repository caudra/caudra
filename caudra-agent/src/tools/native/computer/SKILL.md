---
name: caudra-computers
description: Work in the Linux computers that `caudra serve` runs, through the `computer` module of the `code` tool. Covers commands, files, terminals the user shares, and which calls ask the user. Load before creating, changing or working in a computer.
---

# Working in computers

A computer is a Linux microVM with its own disk. `caudra serve` runs it, and the user sees it on the Computers page of the web UI. Drive it with the `computer` module of the `code` tool. `help("computer")` lists every call.

## Run commands

- `computer.exec(name, command)` runs one command to its end and returns `{ exit_code, output }`. The output is filtered as `shell` filters its own, and a long one comes with an `output_id` that `tool_output` reads.
- `computer.terminal(name)` opens a login shell for work that keeps running, such as a server, a REPL or a program that asks questions. Type into it with `computer.send(terminal, keys)` and read it with `computer.since(terminal, cursor)`, or with `computer.screen(terminal)` for a full-screen program.
- `shell` runs on this machine, never in a computer. Run work meant for a computer through `exec` or a terminal.
- Computers have no desktop calls yet. Use `exec` and terminals.

## Move files

- `computer.read(name, path)` and `computer.write(name, path, text)` read and write text files in the computer.
- `computer.upload(name, local, path)` copies a project file in, and `computer.download(name, path, local)` copies a file out into the project, up to 16 MiB each.

## Ask before you create or remove

- Tell the user in the chat why you need a change before you call `create`, `start`, `stop` or `remove`.
- Call `computer.list()` first and use a computer that fits rather than creating another.
- Remove only a computer the user asked you to remove, or one you created for this task once they agree.

## Which calls ask

- `create`, `start`, `stop`, `remove` and `upload` ask every time, unless Caudra runs with `--yolo`.
- `images`, `list` and `get` ask nothing. Neither do calls on a terminal this session opened that attach to it with `terminal` or `open`, read it with `screen` or `since`, resize it, or close it. Typing into it asks as `shell` does. A rule that denies `computer` calls, in every computer or in that one, still refuses them.
- `read` asks before it reads a file. The user can allow it once, for the session, or always, and that holds only in that computer.
- Commands, opening a shell and keys you type into a terminal ask as `shell` does, and `write` and `download` ask as a file write does. What the user allows holds only in the computer they allowed it in.
- Nothing the user allowed for `shell` on this machine applies inside a computer, and a grant in one computer never reaches another.
- A command the user denied for `shell` is denied in every computer too.
- When the user refuses a call, do not run the same work another way, such as typing it into a terminal.

## Terminals are shared

- The user sees every terminal in a computer and can type into it. Read it with `since` before you send keys, since the user may have typed.
- To show the user a terminal, call `computer.open(name, { terminal })`. Every web page that shows this session opens the terminal in a tab. Without `terminal`, it opens a new shell.
- `opened` counts those pages. At 0, no web page shows this session, as in the terminal UI, an ACP client, the phone app or a linked node, so the user does not see the terminal. Check `opened` before you tell the user they can see it, and close a shell you opened only to show it.
- Changing a terminal another session opened asks every time, and reading one asks once.
- Close the terminals you opened once you are done, unless the user is working in them.
