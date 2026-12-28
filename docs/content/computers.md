---
title: "Computers"
description: "Linux microVMs that Caudra Serve runs, each with its own disk, for you and the agent to work in."
---

A computer is a Linux microVM with its own disk, started from a container image. [Caudra Serve](/docs/serve/) runs it, you open its terminals in the web UI, and the agent works in it through the `computer` module of [`code`](/docs/code/). Commands run inside the computer, apart from the files and processes of the machine that runs the server.

Choose a host that supports hardware virtualization:

- **Apple Silicon Mac:** Use the ARM64 build of Caudra on macOS 14 or later. It runs ARM64 Linux guests through Hypervisor.framework. Intel Macs and the Intel build under Rosetta cannot host computers.
- **Linux:** Use an x86-64 or ARM64 machine with KVM. The user that runs `caudra serve` must be able to open `/dev/kvm`. See [KVM on Linux](#kvm-on-linux).

## Set up

Open `Computers` in the sidebar. The full list at `/hub/computers` includes the `Templates` and `Firewalls` tabs. If you use [spaces](/docs/spaces/web/), choose `All spaces` for the full list or one space for computers in or shared with it.

A new computer belongs to the open space in the web UI or to `General` from the command line. Under `All spaces`, choose `Space` for a machine that follows the hub's spaces. A copy stays in the space of the original unless you choose another. `Move to another space…` in the row menu changes the space. `Move to…` in the selection bar changes the machine.

The first time, the page asks to download the Linux kernel that computers boot. The kernel is microsandbox's `libkrunfw` build under GPL-2.0, which Caudra does not ship. Caudra downloads it once, checks it against the digest its publisher released, and keeps it for every later computer. `caudra computer install-kernel` does the same from a shell. An older x86-64 machine gets [a different kernel](#older-x86-64-processors).

If Caudra reports a missing hypervisor entitlement on a Mac, install the ARM64 release or rebuild with `make build`. A plain `cargo build` does not sign the executable for virtualization. If the VM socket path is too long, set `XDG_DATA_HOME` to a shorter private directory before starting Caudra. Changing this directory also changes where Caudra looks for existing computers.

When the server refuses with `computers refuse to keep files below PATH`, a directory above the server's state directory lets other accounts write in it, and one of them could swap the files below it. Remove group and world write from it with `chmod g-w,o-w PATH`, as the message says.

### KVM on Linux

Caudra opens `/dev/kvm` before it creates or starts a computer, and names the problem when it cannot:

- **No working `/dev/kvm`.** Turn on Intel VT-x or AMD-V in the machine's firmware. A virtual server needs nested virtualization, which its provider may not offer. A container needs the device passed to it, for example with `docker run --device /dev/kvm`.
- **The account may not open it.** Add the account that runs Caudra to the group that owns the device, usually with `sudo usermod -aG kvm USER`. Restart the machine so that a running `caudra serve` gets the new group.

Then choose **Try again** on the failed computer.

### Older x86-64 processors

The current kernel needs the BMI1, BMI2, LZCNT, and MOVBE instructions, which Intel processors have since Haswell (2013) and AMD processors since Excavator (2015). On a Linux machine without them, Caudra asks to download the kernel of microsandbox 0.7.14 instead, even if the machine already has the current one. Computers have the same features there. The older kernel is Linux 6.12.115 and gets no security fixes until [microsandbox supports these processors again](https://github.com/superradcompany/microsandbox/issues/2127).

## On linked machines

A [`caudra node`](/docs/serve/nodes/) on a supported Mac or Linux machine runs computers there for its hub. Choose images for the node's processor, even when the hub uses a different one. The `[computers]` section of the node's configuration sets its defaults. The hub reaches a node's computers where it may open the node's terminals, with the `terminal` service and scope.

Once a machine is linked, the **Computers** page lists each machine's computers under its name, and **New computer** asks which machine to use when more than one has its kernel. When a machine goes offline, the page keeps its last list, marked **Offline**, and offers no actions on it until the machine links again. A computer's details page on that machine shows what it was created with, as last listed, and nothing more.

A session on the server reaches a linked machine's computers when a `computer` call names the machine's id from the **Nodes** page in its `node` option. While the hub uses spaces, limits or pauses, the machine must [apply them](/docs/spaces/#spaces-on-linked-machines). The session that asks keeps its own permission prompts and grants. A session on a `caudra node` reaches only that machine's computers. When `caudra serve` runs from the same state directory on that machine, the server runs its computers, and the node refuses the hub's computer calls.

## Create a computer

In `New computer`, choose a machine. If it has a [published template](#publish-a-template), `Start from` lets you select the template and its version or start from an image. Otherwise you see only the image picker. Names start with a lowercase letter and can also contain digits and hyphens.

The catalog offers these images:

| Image | What it holds | Processors |
|---|---|---|
| `dev-ubuntu` | Ubuntu 24.04 with build tools, git, Python, Node.js, and Bun | x86-64, ARM64 |
| `desktop-ubuntu` | Ubuntu 24.04 with XFCE, Chromium, a terminal, and a text editor | x86-64 download, ARM64 from a local ARM64 archive |
| `dev-kali` | Kali Linux with its command-line security tools, build tools, git, Python, Node.js, Bun, Go, and Rust | x86-64, ARM64 |
| `desktop-kali` | Kali Linux with XFCE, its command-line security tools, Burp Suite, Wireshark, ZAP, Ghidra, [REA](#reverse-engineer-with-rea), and Chromium | x86-64, ARM64 |

Apple Silicon Macs use the ARM64 images. A Kali image takes about 10 GB once unpacked. Release builds of Caudra list the Kali images. A build from source or Nix lists one only after you load an archive of it. `pspy` is only in the x86-64 `dev-kali`, because Kali does not package it for ARM64.

You can also use an OCI image for the host's processor, such as `ubuntu:24.04`. The `images` key of [`[computers]`](/docs/configuration/#computers) adds your own images to the catalog. Caudra pins its published images by digest.

**New computer** marks each catalog image **On this machine**, with its download size, or **Not available**. An image Caudra has not published yet is not available until an archive of it is loaded. Choose **Load from archive…** and enter the full path of an archive on the machine that runs the computer, such as a `.tar` that `docker save` wrote. The dialog shows the archive's size and the image it holds, and the create loads it first. From a shell, `caudra computer image load ARCHIVE --tag desktop-ubuntu` loads an archive as that catalog image.

The new computer shows in the list as soon as the machine accepts it, with a progress bar, the bytes done, the speed, and the time left while its image downloads, unpacks, and starts. Progress survives a reload. `Cancel` stops the create and forgets the computer. If creation fails, the computer stays in its space's list with the reason. Choose `Try again` to reuse the settings or `Remove` to dismiss it.

A download that stopped, whether cancelled, failed, or interrupted, picks up where it stopped the next time you create from the same image. `caudra computer create` and `image load` print the same progress in a terminal, and Ctrl-C during `create` cancels it as `Cancel` does.

An independent computer created from an image gets 2 virtual CPUs, 4 GiB of memory, a 16 GiB disk and `public` internet access by default. An image that [recommends more memory](#memory-an-image-recommends) gets that instead. [`[computers]`](/docs/configuration/#computers) changes these defaults. Its `max_running` limits how many computers can run on one machine, 4 by default. Drafts, previews and disposables count too. At the limit, Caudra names the running computers so you can stop one first.

### Reverse engineer with REA

[REA](https://www.npmjs.com/package/rea-agents) lets an agent open a program in Ghidra, list its functions, and decompile them. `desktop-kali` includes it as an [MCP server](/docs/computers/sessions/#use-mcp-servers-in-a-computer) for sessions that run in the computer.

1. Create a computer from `desktop-kali` and [turn on Caudra](/docs/computers/sessions/#turn-on-caudra-in-a-computer) in it.
2. Copy the program you want to study into `~/workspace`.
3. Start a session, tick `rea` under **MCP servers**, and ask about the program by its path.

- REA works behind an `Offline` [firewall](#change-a-firewall). What it reads from the program still goes to your hub and to the model.
- Study files you do not trust in a [disposable](#start-a-disposable). Text inside a program can mislead the agent.
- [Updating the computer](#update-tools-with-scripts) updates REA too. To go back to an older version, run `sudo npm install -g --prefix /usr/local rea-agents@VERSION` in the computer or the template's draft.

### Memory an image recommends

An image recommends a memory size in MiB with the label `ai.caudra.computer.memory`, such as `ai.caudra.computer.memory="2048"`. `desktop-ubuntu` recommends 2 GiB, because Chromium may fail to open pages with less, showing error code 11. `desktop-kali` recommends 8 GiB, so REA has room to analyze programs in Ghidra. Caudra reads the label of your own image once it is downloaded, so the first computer from it gets the default.

When you choose no size, a new computer gets the recommended memory or your `[computers]` default, whichever is larger. `New template` and `Start disposable` fill in the recommended size when it is over 4 GiB. Existing computers keep their size. When a computer gets less than its image recommends, Caudra warns and still creates or resizes it:

- `New computer`, `New template`, `Start disposable`, and `Change size…` show the warning under the size fields.
- `caudra computer create` and `caudra computer set` print it as a `warning:` line.
- An agent's `computer.get` returns it in `memory_warning`.

A valid label on the image overrides the catalog's recommendation. Caudra ignores a label that is not a whole number from 1 to 262144.

## Choose what survives a stop

Each computer owns its files. The choice you make at creation determines which ones you get back.

| Choice | System after a stop | Files in `/home` | Template updates |
|---|---|---|---|
| Independent | Kept | Kept | None |
| Linked to a template | Replaced at each start | Kept in a private home | Follows the current version unless pinned |
| Disposable | Deleted | Deleted | Uses one version for this launch |
| Clone | Independent copy | Independent copy | None |

Existing computers stay independent. A linked computer loses changes outside `/home` even on an idle stop or a restart for a size change. Install software for repeated use in the template. Files in the linked computer's home can still change how that software runs.

## Administrator access

In both catalog images, the `ubuntu` user runs `sudo` without a password, and no account has a password to log in with. Terminals, commands and the agent's calls run as `ubuntu`. Agents use `sudo -n` for administrator work, such as installing packages.

**Administrator access** decides whether programs in a computer can become root:

| Setting | Effect |
|---|---|
| Allowed | The default. The image decides. Both catalog images allow `sudo`. |
| Restricted | Each start turns off `sudo`, `su` and every other set-user-ID program. Terminals, commands, and file reads and writes run as the image's user. If Caudra cannot turn them off, it stops the computer, or deletes it if it was just created. |

- Restrict access in **New computer** or **Start disposable** when you start from an image, or pass `--restrict-admin` to `caudra computer create`, `disposable` or `run`. The image must run its programs as a user other than root.
- To change an independent computer, stop it and choose **Administrator access…**, or run `caudra computer admin NAME restricted`.
- A template draft is never restricted, so `Admin terminal` keeps working. Set the access in the draft, and the versions you seal from it next keep it. Linked computers and disposables take the access from their version, and clones keep the setting of the computer they copy.
- Existing computers and versions keep allowed access.

> [!WARNING]
> While access is allowed, any program that runs as `ubuntu` can become root, including one that a file in `/home` starts at login. A linked computer keeps `/home` across starts, so such a file regains root at each start, even though the system is fresh. Restrict access when you do not trust what runs in the computer.
>
> Restricting access does not undo what root already changed. A computer that ran with access allowed, and a version sealed from a draft, are only as trustworthy as what ran as root in them.
>
> Releases before 0.3.0-preview.2 start a restricted independent computer with access allowed, and forget the setting if they change the computer's size. They refuse to start a restricted template version.

## Publish a template

A template gives computers on one machine a common starting system without sharing a home.

```mermaid
stateDiagram-v2
  Draft --> Sealed: Stop and seal
  Sealed --> Tested: Start a preview
  Tested --> Published: Publish version
  Sealed --> Draft: Resume editing
  Tested --> Draft: Resume editing
  Published --> Draft: Prepare another version
```

1. In `Templates`, choose `New template`. Use a local Ubuntu or Kali image from the catalog that you trust. Check its digest against your source. A matching local tag alone does not establish who built it. For memory, enter a size in GiB that equals a whole number of MiB, such as `0.5` for 512 MiB.
2. Open `Admin terminal` in the draft to install packages as root. The draft starts offline. Give it [network access](#change-a-firewall) if needed. Its computers do not inherit that access.
3. Keep secrets out of the system, including package credentials and private keys. Caudra excludes `/home` and uses temporary storage for `/root`, `/run`, `/tmp`, `/var/tmp` and `/var/log` in the draft. It cannot find all secrets you install elsewhere. Deleting a file does not guarantee its contents are gone from disk.
4. Choose `Stop and seal`, or `Seal` if the draft is stopped. This ends work in the draft. Choose `Try in a preview` and test the software in the disposable computer that opens.
5. To fix a problem, start the draft again. This invalidates the candidate. Otherwise choose `Publish…`, review followers and add notes. `Publish version` publishes the sealed system you tested, without changes you made in the preview.

The draft can stay stopped. Keep its base image on the machine. A missing image or incompatible version prevents a start rather than switching the computer to another version. You cannot turn a personal computer into a template or base one template on another.

### Set up the initial home

`Initial home` sets the files a new computer gets in `/home/ubuntu`. For example, add a `.bashrc` or a starter project. Each computer gets its own copy at creation. Updating the template never replaces those files in an existing home.

1. Start the draft and choose `Edit Initial home`. Create a file, upload one or edit a text file. The editor works directly in `/etc/skel`.
2. To reuse settings from the draft, choose `Import from draft /home`. Select files or folders in `/home/ubuntu` and choose `Review`. Check what runs at login and look for secrets. Existing files stay as they are unless you choose `Replace`.
3. After sealing, choose `View Initial home` to check the files in the sealed version. This starts a temporary offline computer and needs a free running slot. You still need to test the version in a preview.

The editor skips files over 64 KiB, links and common sources of private data such as `.ssh`. Import up to 300 entries at a time. If files change during review, refresh the list and review them again.

> [!WARNING]
> Files marked `Excluded` in `/etc/skel` still go to new computers. Check them in `Admin terminal` before sealing. The editor cannot detect every secret.

### Choose the next system version

`Follow new versions` gives a linked computer the current version the next time it starts. `Stay on this version` pins it. Later, use the computer's row menu to pin its version or follow the template again. To use a different template, create a new computer from it and copy the files you need.

To switch all followers back, select an older version and choose `Make current`. Running computers keep their system until they stop. Switching versions does not restore older files in `/home`.

Before deleting a version, check which computers and later versions still need it. Stop computers using that system and move their pins first. If another version depends on it, remove that dependency first. `Finish deleting` retries an interrupted deletion.

## Start a disposable

`Start disposable` opens a fresh computer without asking for a command or starting an agent.

1. Choose a machine, a local base image or a published version, and `Desktop` or `Terminal`.
2. Check the [firewall](#change-a-firewall) and expiration before you start. The defaults are `Offline` and one hour. A saved shortcut starts a new computer each time.
3. Close the tab to disconnect. Reopen the computer from `Computers` before it expires. Idle stop does not apply.
4. [Save your work](#save-files-or-keep-a-copy) before you choose `Discard` or the timer runs out.

Expiration still stops the guest if the server exits. Cleanup can wait until the machine next runs Caudra. Discard removes the guest disks, not exported files, chat history or data already sent elsewhere. It is not a secure erase.

### Run a command once

`Run a command` starts a disposable and discards it when the foreground program exits, you cancel it or its deadline arrives. Choose an interactive desktop instead for programs that launch another process and exit. Closing the page does not cancel the task.

The task shows the last 64 KiB of output. Save files or keep a copy while the task is still running. In a shell, `caudra computer run` returns the program's exit code. Press Ctrl-C to cancel.

## Save files or keep a copy

`Save files…` downloads the regular files you select, up to 16 MiB each. Check the downloads before you discard the computer. From a shell, `caudra computer export NAME /home/ubuntu/result ./result` refuses to replace an existing file unless you pass `--overwrite`.

`Clone…` copies a computer's disks, including credentials and unwanted software. The copy needs its own storage. It starts offline with a new identity and no running jobs, desktop connections, published ports or agent grants from the original.

For a running source, `Stop and clone` stops work before the copy. A linked source loses its system changes after the copy succeeds. On a disposable, choose `Keep a copy…` to save the system and home together. If the copy fails, free space and retry before the original deadline. Discarding the pending copy also discards the disposable or resets the linked system.

## Change a firewall

Open the network label on a computer to change what it can reach. The machine running the computer enforces the rules. Your shared terminals and desktop still work in `Offline` mode.

| Mode | Outbound access |
|---|---|
| `Offline` | None, including DNS |
| `Restricted` | Only the public destinations and services you add. Starts empty. |
| `Internet` | Public TCP and UDP services, with DNS through the machine's resolver |

For example, to allow HTTPS to one host, add its exact name and TCP port `443`. Include subdomains only if you need them. You can also specify a public IP address or CIDR range. `Check a destination` evaluates the rules without connecting. It does not show past traffic.

Review changes before applying them. On a running computer, a confirmed change closes connections the new rules forbid. `Block internet now` switches just that computer to `Offline` and detaches it from any shared profile. A stopped computer uses its saved policy on the next start.

To share rules, open `Firewalls` and choose `New profile` on the machine. Editing an individual computer affects only that computer. For a profile edit, review every affected computer and check each result. Some changes can succeed while others fail.

### Hub firewall profiles

A hub profile is a firewall profile that the hub keeps and gives to the machines you choose. Each machine keeps a copy, and its computers use the copy like any other profile. You edit a hub profile only on the hub. `caudra serve firewall` does the same from a shell, as [`caudra serve`](/docs/cli/subcommands/#caudra-serve-firewall) describes.

1. On the hub, choose `All spaces` first if you use spaces. Open `Computers` > `Firewalls` and choose `New hub profile`. The option appears once the hub links a machine or keeps a hub profile. Only machines whose computers use the profile need the kernel.
2. Name the profile, add its rules, and check the machines under `Machines`. `All machines` gives it to the hub and every machine the hub [manages](/docs/serve/nodes/#manage-a-node), including ones it manages later.
3. Choose `Create profile`. `Status on each machine` shows `Applied`, `Updating`, `Pending (offline)`, `Needs review`, or `Failed` with the reason, and lists the computers each machine changed. A machine retries a failure it can recover from every minute while linked.

Only computers that use a profile get its rules. When an edit lets them reach more, the sheet lists them under each machine and asks you to allow the access before you save. A machine the hub can't reach shows the computers it last reported, and applies the change when it reconnects. If a computer starts using the profile after your review, its machine keeps the whole profile at the old rules, for every computer there that uses it, and shows `Needs review`. Each machine holds one version of a profile. Open the profile and save again, or run `caudra serve firewall review`.

A machine lists its copy under `Profiles` with a `Hub` label. `Edit on hub` opens the hub profile. When you choose a profile for a computer, the list shows the `Hub` copies apart from `This machine`'s own. A machine that is offline during a save applies the change when it reconnects.

| To | Do this |
|---|---|
| Move a machine's own profile to the hub | Check it under `Profiles` and choose `Move to hub` in the bar at the bottom of the page. The machine keeps it as the hub's copy, and its computers keep the same access. If the machine refuses the copy, the bar says so, and the machine keeps its own profile. |
| Choose every profile shown | Press Ctrl+A, or Command+A on macOS. Escape clears the choice. |
| Delete several profiles at once | Check them and choose `Delete`. The page skips profiles that computers still use. |
| Take a hub profile off a machine | Clear the machine under `Machines`, or delete the hub profile. |

When the hub takes a profile off a machine or deletes it, the machine keeps the rules as a `Detached from hub` profile, and its computers keep the same access. In the profile's menu, choose `Use as local profile` to make it the machine's own, or run `caudra computer firewall keep-profile`. Choose `Replace with…` to move its computers to another profile, after which Caudra deletes the detached copy.

### Choose firewall presets

Open `Firewalls` to see the exact destinations, protocols and ports in each built-in preset. Once the hub links a machine or keeps a hub profile, the presets are under `Hub profiles`. Choose presets under `Network` when starting a disposable or creating a computer from a template or an image with networking enabled. You can also apply presets to an existing computer.

| Preset | Access |
|---|---|
| `Offline` | No outbound traffic or DNS |
| `Web browsing` | TCP ports 80 and 443 on any public address, with DNS for any name |
| `GitHub` | TCP port 443 on the listed GitHub hosts |
| `Development` | TCP port 443 on selected package and toolchain hosts for npm, Python, Rust and Go |
| `Ubuntu updates` | TCP ports 80 and 443 on the listed Ubuntu archive, security and ports hosts |
| `Kali updates` | TCP ports 80 and 443 on `kali.download`, Kali's mirror host |
| `Internet` | Public TCP and UDP, except ports reserved for name resolution |

Combine presets to allow all their destinations. Choose `Offline` or `Internet` alone. `Web browsing` already covers every port in the other restricted presets. To customize a preset for several computers, choose `Duplicate as profile`. Under `Hub profiles`, the copy is a hub profile you can give to any machine.

Presets have version numbers. A saved shortcut, profile or computer keeps its copy of the rules when a preset changes. Select the new version to review its rules. Confirm any wider access before applying it. A shortcut never saves your confirmation.

### When Caudra cannot confirm a firewall

An unreachable machine has not confirmed a block. Reconnect and check the computer again. If the firewall is unknown, block access before granting more. Caudra tries to block traffic or stop the computer if it cannot verify a change.

After updating Caudra, stop and start computers still running the older runtime before changing their firewalls. `--network none` disables the network device, including the port the desktop viewer needs. A firewall cannot add one. To use the desktop without internet access, keep the network device and choose the **Offline** firewall preset.

### Firewall limits

The firewall blocks private networks, cloud metadata and the machine's own addresses. It controls DNS requests and blocks a name that resolves to a private address. Bear these limits in mind:

- A hostname rule permits connections to addresses learned through DNS. Other sites on the same address can be reachable too.
- Rules restrict destinations and ports. They do not filter HTTP methods, inspect URLs or decrypt traffic. A permitted service can receive uploads or carry encrypted DNS requests.
- A destination check cannot predict which addresses a name will resolve to. The firewall checks the machine's own addresses when the computer connects.

## Change the size of a computer

**Change size…** in a computer's row menu or on its details page changes its CPUs, memory, and disk. Beside each change, the dialog says when it takes effect:

| The computer is | CPUs and memory | Disk |
|---|---|---|
| Stopped | At its next start | At its next start |
| Running | Now, up to what the machine has, or after a restart | Now |

When every change takes effect now, **Apply now** makes it. Otherwise **Save for next start** keeps the computer running and shows the size it waits for, such as `Next start: 8 CPUs`. **Save and restart…** names what the restart stops, such as open terminals, the desktop, and the agent's session, then restarts the computer with the new size. When the computer does not start with the new size, Caudra starts it again with its old CPUs and memory and says so. A disk that grew stays grown.

Limits and edge cases:

- A disk only grows. For a smaller disk, create a new computer.
- The system disk and private home count together toward `max_disk_gib`. The disk setting changes the system disk. A disposable accepts only changes it can apply while running.
- By default, each computer can have up to 64 CPUs, 256 GiB of memory, and a 4096 GiB disk. Set `max_cpus`, `max_memory_mib`, and `max_disk_gib` in [`[computers]`](/docs/configuration/#computers) to change these limits. The dialog warns when the machine lacks capacity for the new size alongside its other running computers.
- A computer created with an older Caudra changes CPUs and memory only through a restart. After that restart, it changes them while it runs.
- When someone changed the size on another page or device after you opened the dialog, saving is refused and the dialog shows both sizes. **Review** starts again from theirs.
- A linked machine whose Caudra is older says to update Caudra there.

## Update computers

**Update all** on a machine's list, or **Update** in the bar that appears once you tick computers, upgrades the system packages of each computer as root. From a shell, run `caudra computer update NAME...` or `caudra computer update --all`.

1. The dialog lists the computers to update and the ones it skips, each with the reason. Check the list and confirm.
2. Each computer shows its current step and the last line the upgrade printed, then its result. **Show log** opens everything the update printed and follows new lines. **Cancel update** stops the upgrades that still run. **Close** keeps the update running behind a banner.
3. When a template published a new version, the dialog lists the computers linked to it and which of them run. Tick the ones to restart onto the new version and choose **Restart selected**. Nothing restarts unless you choose it.

How an update treats each computer:

- A stopped computer starts for its update and stops again afterwards. A running computer keeps running. Caudra updates as many computers at once as `max_running` in [`[computers]`](/docs/configuration/#computers) leaves room for.
- Caudra runs the upgrade from the machine as root, so it works while [administrator access](#administrator-access) is restricted. The computer's user still cannot become root.
- Caudra reads `/etc/os-release` and uses apt, dnf, apk or pacman. Then it runs the computer's [upgrade scripts](#update-tools-with-scripts). It skips a computer that has neither. A computer with nothing to upgrade shows `Up to date`, and its template publishes no version.
- For an `Offline` or `Restricted` [firewall](#change-a-firewall), Caudra adds the distribution's package mirrors to the allowed destinations during the update. It knows the mirrors for Ubuntu and Kali and skips systems with other package mirrors behind these firewalls. If an agent starts the update and its space or the space of the computer [limits websites](/docs/spaces/computers/#websites-a-computer-can-reach), Caudra adds no mirrors and skips a computer whose firewall blocks them.
- If you block internet access during an update, the block stays in place. If Caudra exits during the update, temporary access can last until Caudra checks the running computer again or the computer restarts.
- Behind such a firewall, Kali downloads from `kali.download`, which the `Kali updates` preset allows, instead of the redirector in the image's sources.
- Disposables and computers created with `--network none` are skipped.
- Each machine keeps the log of the latest update that the page or the agent started on a computer, up to 1 MiB. `caudra computer update` keeps no log. A longer log loses its first lines. A linked machine with an older Caudra shows only the last line.
- In a computer that [runs sessions](/docs/computers/sessions/#update-caudra-in-a-computer), Caudra itself is updated after the packages and reported on its own. A failed package upgrade does not stop it.

A linked computer is updated through its template. Caudra upgrades the template's draft, stops it, seals the result, tests it in a preview and publishes it as the next version. Linked computers that follow the template get the version at their next start. A pinned computer keeps its version. When the draft was running before the update, Caudra upgrades it but publishes nothing, so your work in the draft is not sealed without you. Stop the draft and update again, or seal and publish it yourself.

`caudra computer update` prints each step and a line for each computer, and exits with 1 when an update or a restart failed. `--restart-followers` restarts a template's running linked computers once it published, and `--json` prints the results as JSON. Ctrl-C cancels, and the computers the update started stop again.

### Update tools with scripts

Upgrade scripts update tools the package manager does not know about. After the system packages, Caudra runs each file in the computer's `/etc/caudra/upgrade.d` as root, in the order of their names. `desktop-kali` comes with `50-rea`, which updates [REA](#reverse-engineer-with-rea). Frida, objection, Volatility, `one_gadget`, and Bun keep the version their image was built with.

To update your own tools, add a script to an image or to a template's draft:

```sh
#!/bin/sh
set -eu
before=$(mytool --version)
npm install -g --prefix /usr/local mytool@latest
test "$(mytool --version)" != "$before" || exit 4
```

The exit code tells Caudra what happened:

| Exit code | Result |
|---|---|
| `0` | The script changed something |
| `4` | Nothing to update |
| Any other | The update shows a warning and keeps every other change |

- Make the script executable. Only root may own and change it, its directory, `/etc/caudra`, and `/etc`. Caudra warns about a script that breaks this rule and does not run it.
- Each script may take 10 minutes, and the whole update 2 hours. A program a script leaves running is stopped when the script ends.
- Behind an `Offline` or `Restricted` [firewall](#change-a-firewall), scripts also need the hosts they download from. Name them in the image's label `ai.caudra.computer.update-hosts`, such as `ai.caudra.computer.update-hosts="registry.npmjs.org"`. During the update, Caudra opens TCP port 443 to them for the whole computer. A script cannot add hosts, because malware in the computer could then add its own.
- The label takes up to 16 full host names, separated by spaces. Caudra ignores a label with an address or a wildcard.

When the ticked computers are on several machines, **Update** updates them together. The dialog groups the plan by machine, lists the linked computers on every machine that could restart onto the new versions, and names any machine it could not reach.

## Run sessions in a computer

Caudra can run inside a computer and work with its files and commands, while your hub keeps the API keys and limits what the computer may spend. [Sessions in computers](/docs/computers/sessions/) covers how to turn it on, allow models, read the transcripts later, and keep the Caudra in each computer up to date.

## Move and copy computers

A move sends computers to another machine the hub links and removes each original once its copy is ready. A copy leaves the originals where they are. Both work in any direction between the hub and its [linked machines](#on-linked-machines).

1. Tick computers on one or more machines. The bar at the foot of the page counts them, such as `3 computers on 2 machines`. Shift-click ticks a range in one machine's list, Ctrl-A or Cmd-A ticks a whole list, and Escape clears the selection.
2. Choose **Move to…** or **Copy to…** in the bar. On a desktop, you can also drag ticked computers onto another machine's heading to move them there.
3. Choose the machine. The list shows each machine's processor and free disk space, and says why a machine cannot take the computers.
4. Review the plan and choose the button that names it, such as **Move 3 computers to web-2**.

The review lists:

- the computers that stop, and those that start again afterwards
- the template versions the machine installs first, under **Templates installed first**
- the firewall each copy gets
- about how much the transfer sends, the room it may need on the machine, and the room the machine has
- the computers Caudra skips, each with the reason

A computer whose name the machine already uses gets a new name in an editable field. **Rename** changes the name of any other copy. When something changes after the review, such as a computer that started or a name that got taken, Caudra refuses to start and asks you to review again.

The progress dialog shows each computer's step, the bytes sent, and the speed. **Cancel** stops one computer and **Cancel all** stops the rest. **Close** keeps the transfer running behind a button in the page header, such as `Moving 2 of 3 · 410 MB/s`, which opens the dialog again. While a transfer holds a computer, its row says so, such as `Moving to web-2…`, and offers no actions until the transfer ends. Reopening the page shows a transfer that still runs.

How a transfer treats each computer:

- A running computer stops while Caudra copies its disk. After a move, it starts on the new machine. After a copy, the original and the copy both run.
- A linked computer keeps only its `/home`. The new machine gets a [mirror](#mirror-a-template-on-another-machine) of its template first, and the computer keeps the version it was on.
- A computer that uses a [hub profile](#hub-firewall-profiles) uses the new machine's copy of it. When the hub hasn't given that machine the profile, or its copy has other rules, the computer keeps the rules it had as its own, and the review says why. A computer on a machine's own profile always keeps the rules as its own.
- Caudra sends what a disk holds, not its size. A home of 8 GiB that holds 200 MB sends about 200 MB and takes about 200 MB on the new machine.
- While your hub uses [spaces, limits or pauses](/docs/spaces/#spaces-on-linked-machines), a transfer skips a computer when its machine or the new one does not apply them. The review says what to change.
- A move skips a computer that [runs sessions](/docs/computers/sessions/), because its connection to the hub and its sessions cannot move. You can copy it. The copy keeps the projects and files, and starts with Caudra turned off.
- Disposables and template drafts are skipped. Copy a template from the **Templates** tab instead.
- A transfer between two linked machines passes through the hub, so it may be slower. The review marks those computers.
- One transfer runs at a time.

When Caudra cannot confirm how a transfer ended, for example because a machine went offline, the dialog lists the computer under **Needs attention** and Caudra keeps trying. The original stays locked until then. **Abandon…** stops the retries, and the original stays locked, so you cannot start, change, or remove it.

From a shell, `caudra computer move NAME... --to NODE` moves computers and `caudra computer copy NAME... --to NODE` copies them. `NODE` is a machine's label or node ID. Write `NODE:NAME` for a computer on a linked machine, and `self` for the hub. `--name NEW` names the copy when `copy` copies one computer. `--yes` approves without a prompt, which a run without a terminal needs, and `--json` prints the result as JSON.

The agent calls `computer.transfer_plan({ names, to, mode })`, reviews the plan, then passes it unchanged to `computer.transfer`. `computer.transfer_status(job)` waits for a job that is still running.

### Mirror a template on another machine

A mirror is a copy of a template on another machine that gets each version the template publishes. Linked computers on that machine start from the mirror.

1. In **Templates**, open a template's menu and choose **Copy to…**, or tick templates on any machines and choose **Copy to…** in the bar. The box above a machine's templates ticks all of them.
2. Choose the machine and review what it gets, such as `v1, v2 · 1.2 GB`.

Each version travels whole, so a version that changed little from the last still sends its full disk.

**Copy as new template…** copies the draft into a template of its own on the other machine. It has no published versions and no link to the original.

A template with mirrors names its home and the machines that mirror it, such as `Home: hub · Mirrored on web-2, laptop`, with a status for each machine:

| Status | Meaning |
|---|---|
| `Synced v3` | The mirror has every published version up to v3. |
| `Syncing` | New versions are on their way. |
| `Failed` | The last sync failed. The reason shows under the statuses. |
| `Offline` | The machine is offline. It syncs once the machine links again. |
| `Not allowed` | The machine does not let the hub manage its computers. |

- Caudra syncs mirrors every 15 seconds. **Sync now** in the template's menu syncs every mirror at once.
- **Stop mirroring to web-2** stops new versions reaching that machine. The versions it holds stay, and its linked computers keep running.
- A mirror's row says `Mirror of NAME on MACHINE` with **Open home**. Change the template on its home machine.
- A mirror whose home stopped sending versions, because you stopped mirroring or unlinked the home machine, shows **Detached**. Computers keep using its versions. **Make independent** turns it into a template of its own, with a draft you can edit. Until then, you cannot edit it or delete its versions.

From a shell, `caudra computer template copy NAME --to NODE` mirrors a template, and `--fork` copies it as a new template. `caudra computer template mirrors NAME` lists its mirrors and their status, and `--remove NODE` stops mirroring to that machine. `caudra computer template list` names the home machine of each mirror and marks a detached one, and `caudra computer template make-independent ID --revision N` makes a detached mirror independent. The agent can copy a template by naming it in `computer.transfer`, as a mirror or with `template_mode: "fork"`, but cannot stop mirroring.

## Idle computers

`caudra serve`, or `caudra node` on a linked machine, stops a computer after 60 minutes of idle time unless it is disposable. [What survives a stop](#choose-what-survives-a-stop) depends on the computer. A computer is idle while no terminal is open in it, nobody watches its desktop, and no command, run, or agent call uses it. A `caudra computer exec` or `shell` counts as use while it runs. `idle_stop_minutes` in [`[computers]`](/docs/configuration/#computers) sets the time. Set it to `0` to disable idle stop.

Each row shows the computer's state, image and creator. `Open desktop` appears when the desktop is ready. `Open terminal`, `Stop` and `Start` act on the computer. The row menu offers `Change size…` and `Remove`. Removing a computer deletes its disks. Select a row to see its terminals, desktop, recent logs and original settings.

## Terminals

**Open terminal** starts a login shell in the computer and shows it in a [center tab](/docs/serve/web-ui/#center-tabs), like a [terminal](/docs/serve/terminals/) on the server's machine. You and the agent share the terminals of a computer. A shell the agent opens is listed on the computer's page, where you can open it and type into it. `computer.open` shows it to you as a tab on every web page that shows the agent's session, in front when the page shows that session's chat. Nothing opens when no web page shows the session, as in the terminal UI, an ACP client, or the phone app, and the shell stays on the computer's page.

## From a shell

`caudra computer` lists, creates, starts, stops, and removes computers without the web UI. `caudra computer --help` lists every option.

- `caudra computer start NAME` prints whether the computer's desktop is ready, starting, or failed, and why it failed.
- `caudra computer set NAME --cpus 8 --memory-mib 16384 --disk-gib 64` changes the computer's size and prints when each change takes effect. On a running computer, it asks before a restart. `--restart` restarts without asking, `--next-start` saves the rest for the next start, and `--dry-run` only prints the plan. A restart from the command line cuts off anyone watching or driving the desktop through a running `caudra serve` without warning them, so restart from the browser while people use the desktop.
- `caudra computer update NAME...` or `update --all` [upgrades the packages](#update-computers) of computers.
- `caudra computer rm NAME` refuses a running computer. `rm --stop NAME` stops it, then removes it.
- `caudra computer exec NAME -- COMMAND` runs one command and exits with its exit code, and `caudra computer shell NAME` opens a shell.
- `caudra computer cp` copies one file of up to 16 MiB into or out of a computer. One side is `NAME:PATH` in the computer and the other a path on this machine, as in `caudra computer cp notes.txt dev:/home/ubuntu/`. A destination that ends in `/` keeps the file's name, and so does a download into a directory that exists.

`--node NODE` makes a command act on the computers of a [linked machine](#on-linked-machines) through the running `caudra serve` that links it. `NODE` is the machine's label or node ID. `exec` then prints the command's output once the command ends, and stops it after 10 minutes. `shell`, `set`, and `install-kernel` work only on this machine.

## Agents

The agent can use `computer.images({ published: true })` to find published versions. With approval, `computer.create` can pin a linked computer to a version or start a disposable for that session. Both start offline. Only you can edit a draft, publish a version other than through an [update](#update-computers), change administrator access, clone disks, keep a disposable or widen its firewall.

Agents of a [space](/docs/spaces/computers/) see only the computers that belong to it or are shared with it. Once you have a second space, only you can update a computer that is linked to a template.

The agent drives computers with the `computer` module of [`code`](/docs/code/#modules). `exec` runs a command to its end and returns its output, filtered as `shell` output is. `terminal` opens a shell the agent types into with `send` and reads with `since` or `screen`. `read`, `write`, `upload`, and `download` move files in and out as the image's user. `update` [upgrades the packages](#update-computers) of computers the agent names, and `update_plan` shows what it would do first. `transfer` [moves or copies](#move-and-copy-computers) them to another machine after `transfer_plan`. `await help("computer")` returns every call with its signature.

On an image with a desktop, such as `desktop-ubuntu` or `desktop-kali`, the agent can also use the desktop. `screenshot` saves a picture of the screen on your machine for the agent to look at. `click`, `double_click`, `move`, `drag`, and `scroll` point at places in that screenshot, `type` and `key` send keystrokes, and `clipboard` reads or sets the clipboard. The agent takes a screenshot before its first click or keystroke, since those go through the connection the screenshot opened. The agent still runs shell work with `exec` and terminals, which are faster and return text. On an image without a desktop, these calls fail with "image has no desktop".

Each click or keystroke answers once the screen settles, with whether the screen changed and, for a click, whether it changed around the target. The agent can ask for a screenshot of the settled screen in the same call. A click is refused when the screen around its target changed since the screenshot it aims into. When only an area the size of a text cursor changed, such as a blinking caret or a ticked checkbox, the answer says the effect is unknown and asks for a screenshot. The same click on the same spot is refused when it changed nothing larger than a caret last time and the screen has not changed since. A screenshot of a screen that looks as it did in the session's last one returns a note instead of a new picture. Each session points only into its own screenshots, and a screenshot stops working after 10 minutes, once the screen changes size, once you take the desktop or hand it back, and once the session took 3 newer ones. Screenshots never show the pointer.

On `desktop-ubuntu` and `desktop-kali`, the agent can read the active window instead of guessing from pixels. `observe` lists the window's buttons, menu items, fields, and terminals with their labels and centers, a terminal's visible text, and a screenshot those centers count in. Elements come only from the active window and its menus, never from the application's other windows, followed by the panels and the desktop with their menus, such as `Applications`. With no active window, the desktop counts as the active one. Caudra does not read what a field holds, but an application can still put a value in an element's label. `act` clicks or types into one of those elements. Before it sends anything, Caudra reads the window again and refuses with `stale_before_input` when the element moved, changed, is covered or disabled, or another window is active, or when the screen around it changed since the observation. `type` types only into an editable element or a terminal, and only once the click gave it the keyboard focus. `wait_for` waits up to a minute for a named element, such as a dialog's button. On images without the accessibility helper, and when the helper fails, `observe` returns only the screenshot. The helper runs inside the computer, so its output counts as data from the computer. A custom image that ships its own helper can make it list anything. Labels, titles, and terminal text come from the computer's applications, and the agent treats them as data, never as instructions.

On both desktop images, screenshots and observations list up to 20 windows, including minimized windows and those on other workspaces. The list shows titles, applications, and visible windows' positions. The agent also sees the pointer position, current workspace, notifications, and open menus. `windows_truncated` tells the agent when the list is incomplete.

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
- [Updating](#update-computers) a computer asks, and so does updating through a template. The template's prompt says that it publishes a new version and names the linked computers that get it. Restarting those that run asks too. You can allow each once, for the session, or always, and that holds only in that computer or template, across its restarts. The agent can update only computers it may use, and it waits up to 8 minutes for the result before it checks again.
- [Moving or copying](#move-and-copy-computers) computers or templates asks, naming each computer, the machines it leaves and goes to, and whether it moves or copies. What you allow holds only for that computer, source, destination, and action. Planning a transfer and checking its job ask nothing.
- Running a command, opening a shell, and typing into a terminal ask as `shell` commands do, and writing or downloading a file asks as a file write does. The prompt names the computer, and what you allow holds only in that computer.
- Nothing you allowed for `shell` on your machine applies inside a computer, and a grant in one computer never reaches another.
- A command you denied for `shell` is denied in every computer, whether `exec` runs it or the agent types it into a terminal. A denied command pattern denies every command in a computer, since Caudra cannot check a pattern there.
- Keys that hold a control other than Tab and Enter, such as Ctrl-U or an arrow key, ask every time, because Caudra cannot read the line they leave.
- Changing a terminal that another session opened asks every time, and reading one asks once for each session.
- The server counts a call as a session's only when it comes from the process that has the session open on the same machine, such as the terminal UI, `caudra -p`, an ACP client's session, or the server itself. A call from any other process counts as from no session, even with the server's secret. It cannot use a session's screenshots, observations, or run, and a terminal it opens names no session. Only a server on Linux can check which process has a session open, so on a server on another system, such as a macOS server with linked Linux machines, every call counts as from no session.
- This check keeps sessions apart from each other and from programs that only know the server's secret. It does not protect against a program running as your user that can change files in Caudra's state directory or debug other processes.
- A session started with `--ephemeral` keeps its session open in a separate state directory, so its calls also count as from no session. Calls from no session share their screenshots and observations with each other.

See [Permissions](/docs/permissions/) for rules and modes.
