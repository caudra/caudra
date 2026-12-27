---
title: "Sessions in computers"
description: "Run Caudra inside a computer, choose the models and limits it gets, and read its sessions later."
---

Caudra can run inside a [computer](/docs/computers/), with that computer's files and commands as its workspace. You start the sessions from your hub, which is the machine that runs `caudra serve`. The hub keeps your API keys, sends every model request, and counts what each one costs.

```mermaid
flowchart LR
  You[You, on the hub's web UI] --> Hub[Hub: keys, limits, usage, kept copies]
  Hub --> Model[Model provider]
  Hub --> Guest[Caudra in the computer: agent, files, commands]
```

This is separate from the `computer` module, with which a session on your own machine [works in a computer](/docs/computers/#agents). A session in a computer sees only that computer.

## What leaves the computer

A session sends what it reads in the computer, such as file contents and command output, to your hub and to the model you choose. The connection to the hub does not use the computer's network, so sessions also work behind an `Offline` [firewall](/docs/computers/#change-a-firewall), and their text leaves the computer there too.

No API key or provider sign-in enters the computer.

## Turn on Caudra in a computer

Turning on Caudra installs it in a private disk of the computer. It spends nothing and allows no model.

1. Open the computer from the **Computers** page and choose the **Sessions** tab.
2. If the machine has no build for its computers yet, choose **Download**. Caudra gets the Linux archive of its own version from its GitHub release and checks it. To avoid the download, [stage an archive](#stage-a-build-without-a-download) instead.
3. Choose **Turn on**. A running computer stops, and starts again with Caudra installed. Programs running in it end, and files in `/home` stay.
4. [Allow models](#allow-models-and-set-limits).

| Computer | Runs Caudra |
|---|---|
| Independent, or linked to a template | Yes |
| Disposable on the hub's own machine | Yes, if you tick **Run Caudra here** in `Start disposable`. You cannot add it later |
| Disposable that runs one command, or on a linked machine | No |
| Template draft or preview | No |

- A template, a clone, or a copy never carries Caudra along. Turn it on again in the new computer.
- A computer that runs Caudra cannot [move](/docs/computers/#move-and-copy-computers) to another machine. You can copy it, but stop a computer that is linked to a template first. That copy keeps `/home` and starts from the template's system.
- Sessions run as the image's user, whether [administrator access](/docs/computers/#administrator-access) is allowed or restricted.

### Turn off Caudra in a computer

**Turn off…** on the **Sessions** tab stops a session that is answering and ends the computer's access to your models. A model request that was already sent may still finish, and its cost counts. Copies kept on the hub stay. You can no longer open sessions that were kept only in the computer. Removing the computer, or discarding a disposable, does the same.

## Allow models and set limits

**Allow models** on the **Sessions** tab chooses which models the computer's sessions may use and what they may cost. Until you save it, no session can start.

- The list shows models with a known price, context window, and output limit. Anthropic needs an account with an API key. Your own [custom providers](/docs/providers/#providers-toml) work too, and a local one may have a price of zero. Subscription sign-ins and Amazon Bedrock are not offered.
- You can allow up to 16 models. If a program in the computer names none, Caudra uses the first one that the computer's [space](/docs/spaces/) allows.
- **Limits for one turn** and **Limits for one day** cap the cost. **More limits** caps tokens, requests, and requests at once.
- The hub refuses a request before it sends it when the request could go over a limit. It counts a long conversation by its size, so set a turn limit well above the cost of one request. A request that was cut off counts with the most it may have cost, because its real cost is unknown.
- Saving a change stops a session that is answering in the computer. **Remove access** ends all model use and leaves Caudra installed.

**Who can start a turn** decides whether programs in the computer may ask for one:

| Choice | Effect |
|---|---|
| `You and the computer` | Programs in the computer can [ask for a turn](#ask-from-inside-the-computer), within the same limits. Suggested for computers you keep |
| `Only you` | Turns start only from the hub. Suggested for disposables |

[Usage](/docs/serve/usage/#computers) shows what each computer spent. If the computer belongs to a [space](/docs/spaces/computers/#sessions-in-a-computer-of-a-space), the limits and the budget of that space hold as well.

## Start and continue a session in a computer

**New session** on the **Sessions** tab starts a session while the computer runs and is **Connected**.

1. Write the prompt.
2. Enter a folder inside `~/workspace` of the computer, or leave the field empty for the workspace itself. Caudra creates `~/workspace` when it is missing. It refuses a folder outside it, and a path that contains a symbolic link.
3. Choose the model, the tools, and any [MCP servers](#use-mcp-servers-in-a-computer).
4. Choose [where the transcript is kept](#where-transcripts-are-kept), then choose **Start**.

| Tools | What the agent may do |
|---|---|
| `Read only` | Read and search files in the session's folder. It runs no commands. This is the default |
| `Ask first` | Also change files and run commands. Each call waits for your answer on the hub: **Allow once**, **Allow for this turn**, or **Deny**. A command that only reads inside the session's folder does not wait |

The answer appears as the model writes it. Closing the page does not stop the session, and you can open it again from the list. **Stop** ends the turn. To continue, open the session and send another prompt. Each prompt chooses its model and tools anew, so `Ask first` does not carry over.

When a conversation no longer fits the model, Caudra summarizes the earlier part. The summary uses the same model and counts against the same limits.

A computer does not [stop for being idle](/docs/computers/#idle-computers) while a session answers in it. The connection between turns does not keep it running.

Sessions in computers have these limits:

- No subagents, plugins, memory, web tools, or images.
- `AGENTS.md` files and skills in the project are not loaded. Name the file in your prompt if the agent should read it.
- A turn ends after 64 steps.
- One computer answers in up to four sessions at once.
- A session continues only in the computer it ran in.

## Use MCP servers in a computer

A session can use the [MCP servers](/docs/mcp/) set up in its computer. **MCP servers** in the form for a new session, and beside the prompt of an open one, lists them. None is picked at first. Your pick stays for the session's next prompts until you reload the page or close the app. The list is hidden when the computer has no servers.

> [!WARNING]
> A picked server runs without asking, in `Read only` sessions too. It can change files and run programs in the computer. Your choice under **Tools** covers only the agent's own file and command tools.

`desktop-kali` comes with [`rea`](/docs/computers/#reverse-engineer-with-rea). To add your own, edit `~/.config/caudra/mcp.toml` in the computer:

```toml
[mcp.notes]
command = ["/usr/local/bin/notes-server", "--stdio"]
```

- Write the full path of the command. Servers find other programs only in `/usr/bin` and `/bin`.
- Only servers that Caudra starts with a `command` are offered. Servers with a `url`, disabled servers, and a project's own MCP file are left out.
- You can pick up to 16 servers. A server that fails to start does not stop the turn, and the agent sees the reason. The next prompt starts it again.
- A server keeps running between prompts, so it can keep a file open. It stops after 10 minutes without a turn, or when you change which servers are picked.
- A turn that a program [asks for inside the computer](#ask-from-inside-the-computer) gets no MCP servers.

## Where transcripts are kept

Each session's transcript is kept on the hub or only inside the computer. You choose when the session starts, and **Model access** sets the choice that is offered first.

| Choice | Effect |
|---|---|
| `Keep on hub` | The default. The hub keeps a copy that you can read while the computer is off or its machine is offline, and after the computer is deleted |
| `Keep inside computer` | The hub stores no transcript. It is deleted with the computer, and the **Sessions** tab does not list the session |

A copy on the hub is read-only. It is updated after each turn. `Incomplete` marks a copy that may lack the newest messages, which arrive once the computer is connected again. For a disposable, wait until the mark is gone before you discard the computer.

- Very long tool results are cut to 256 KiB. A session with more than about 16 MiB of text loses older tool output and reasoning first. `Part of this stayed in the computer.` marks each cut.
- **Delete copy…** removes the hub's copy. The session stays in the computer and is no longer copied.

### Read kept sessions from a terminal

`caudra computer sessions` reads the copies on the hub. The computer does not need to run.

```bash
caudra computer sessions dev
caudra computer sessions dev ses_01jcz6vq8hf3t9xw2y5kbn4m7a
caudra computer sessions --node web-2 dev --json
```

The first form lists the sessions, and the second prints one. For a computer you removed, or one whose machine is offline, pass its ID instead of its name. The web UI lists the computers of an offline machine only until you reload the page, so read their copies here after that. In the terminal UI, `/computers` opens the same copies.

In `/computers`, `Enter` opens a session and `Esc` goes back. `n` and `p` move between messages, `y` copies the transcript, and `Ctrl+R` reads the copies again.

Starting a session, allowing models, and answering permission prompts need a signed-in browser or phone, and no command does them. This does not stop a program that runs as you on the hub, because it can sign in as you.

## Ask from inside the computer

A program or a script in the computer can ask for a turn when **Who can start a turn** is `You and the computer`. Open a terminal in the computer and run:

```bash
cd ~/workspace/shop
/opt/caudra-node/caudra node ask "Why does the build fail?"
```

| Flag | Effect |
|---|---|
| `--directory DIR` | Work in this folder of the workspace. Defaults to the current one |
| `--session ID` | Continue this session of the computer |
| `--model MODEL` | Use one of the allowed models. Defaults to the first one that the computer's [space](/docs/spaces/) allows |
| `--allow-changes` | Let the agent change files and run commands. You approve each call on the hub, never in the computer |

The command prints the answer as it arrives and exits with 1 when the turn did not finish. The session appears on the **Sessions** tab like any other. The hub applies the limits, so no program in the computer can raise them.

> [!WARNING]
> Any program that runs as the computer's user can ask for a turn. Choose `Only you` when you do not trust what runs in the computer, or set a low daily limit.

## Update Caudra in a computer

Caudra in a computer must have the same version as Caudra on the computer's machine and speak the hub's computer protocol. After you update the machine, add the new Linux build with **Download** or [from a shell](#stage-a-build-without-a-download). The **Sessions** tab then says that a newer build is ready. The image the computer was made from does not matter, because Caudra is on a disk of its own.

- **Update Caudra** on the tab installs the new build. In a running computer only Caudra restarts, and your programs keep running. In a stopped computer the build is installed at its next start.
- [Updating computers](/docs/computers/#update-computers) in the web UI or with `caudra computer update` does this for each computer after its packages, under **Caudra in computers**. It skips a computer whose session is answering. The agent's `computer.update` upgrades packages only.
- Update a linked machine's Caudra before the computers on it. The machine and the hub may have different versions as long as both speak the same computer protocol. Otherwise the tab asks you to update the machine.
- `The last restart of Caudra in this computer was never confirmed` means that the machine lost track of a restart. **Update Caudra** installs the build again.

### Stage a build without a download

A machine keeps the last four Linux builds of Caudra it verified. There are two ways to add one from a shell, on the machine that hosts the computers:

```bash
caudra computer update --download-node
caudra computer update --stage-node ARCHIVE --sha256 DIGEST
```

`--download-node` gets the archive from the GitHub release of the Caudra you run. `--stage-node` takes an archive you copied there, so the machine needs no internet access. Use the Linux musl archive for the machine's processor, which on Apple Silicon is the Linux ARM64 one. Take the digest from the release's `sha256sums.txt` or from your own build system, never from beside a copy you do not trust.

Caudra checks that the archive has its own version, link protocol, and computer protocol, and that it holds a static binary for the machine's processor and its licenses. Staging starts no computer and allows no model.

### Install a staged build from a shell

With `--stage-node`, `--for-computer ID` selects the build for one stopped computer that already runs Caudra for the hub on this machine. Take the ID from `caudra computer list --json`. The build is installed at the next normal start. A start for a package upgrade does not install it.

To replace the build in a running computer, add `--restart-node REVISION` with `lifecycle.revision` from the same list. Wait until no session answers. If you lose the reply, repeat the command with the same revision. A restart that already happened is not repeated.

## Sessions on a linked machine

A computer on a [linked machine](/docs/computers/#on-linked-machines) can run sessions for your hub after someone on that machine allows it. Access to the machine's terminals does not include it.

1. Stop `caudra serve` on the linked machine if it runs there.
2. Start the node with the pair that the **Sessions** tab shows:

    ```bash
    caudra node --forward-computer HUB_ID:COMPUTER_ID
    ```

3. On the hub, [turn on Caudra](#turn-on-caudra-in-a-computer) in the computer.

- Repeat the flag for each computer. It takes IDs, not names or wildcards. `caudra link list` prints the hub's ID, and `caudra computer list --json` the computer's.
- The flag lets the hub install, update, and restart Caudra in that computer and connect to it. On the hub, **Download** has this machine get the Linux archive of its own Caudra version from the GitHub release. The flag allows no model.
- Starting the node without the flag ends the hub's access and leaves Caudra installed.
- The hub pays for the sessions and keeps their copies. The traffic between the hub and Caudra in the computer passes through the linked machine encrypted, but whoever controls that machine controls the computer.
- A disposable on a linked machine cannot run sessions, because the flag needs the ID of a computer that exists.
