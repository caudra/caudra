---
title: "Managed sandboxes"
description: "Manage VM profiles, images, network policy and reviewed file transfers (experimental)."
---

Use a managed sandbox when Caudra should create or attach to an e2b-libvirt VM and use its Workcell workspace. Sandboxes are optional. A fresh run without a workspace selector uses the embedded local Workcell. Saving a profile or opening the manager does not allocate a VM or export files.

The terminal UI, model connections, credentials and conversation state stay on the client. Workspace tools run in the selected sandbox. Client-local extensions remain client-local. The same [remote identity and project-trust rules](/docs/remote-workspaces/#project-context-and-trust) apply, with no fallback to local execution if attachment fails.

Managed sandboxes are experimental and off by default. Turn them on with `sandboxes = true` under `[experimental]` in the global `caudra.toml`, then restart Caudra. See [Experimental features](/docs/configuration/#experimental-features). Sandboxes reach Workcell over the same transport as a [remote workspace](/docs/remote-workspaces/) and still work with `experimental.remote_workcell` off. While the switch is off, `caudra sandbox`, `caudra auth sandbox`, `--sandbox`, `--sandbox-resume`, the `/sandbox` manager, and the workbench Transfer view are unavailable, and so are `caudra remote` and `/remote` for sandbox sessions. Turning the switch off never stops or deletes anything. A running sandbox keeps running and keeps billing, so pause or delete it before you turn the switch off.

## Compatibility and release status

Caudra and the first-party Workcell crates share the root `Cargo.toml` release version and lockfile. The standalone `workcell-mcp` binary inherits that version. Deployed clients and servers can have different release versions. Connection checks use supported protocols, versioned contracts and required capabilities. Matching version labels alone do not establish compatibility.

Protocol, tool-contract and persisted-format versions are independent of the package version. Reviewed transfers require compatible remote contracts, and empty-directory publication requires its additional negotiated capability. There is no raw-transfer fallback.

During previews, use client and server builds from the same source release as the baseline. Test other release pairs across versions before you treat them as supported. Discovery checks and same-source tests do not establish a cross-version support window. A newer server is not automatically compatible with an older client.

Pin deployed Workcell binaries by digest and retain their source revision in your build records. Managed images use immutable catalog revisions. Updating Caudra does not replace the Workcell binary in existing sandboxes. Build or import a reviewed image revision for new instances. Plan upgrades of existing instances separately, after you resolve in-flight operations. See [Images and template catalog](#images-and-template-catalog).

Use compatible Caudra, e2b-libvirt and in-guest Workcell builds. Image manifests require `protocolVersion = "2026-07-28"`, `transferProtocol = "workcell-reviewed-v1"`, `remoteWorkspace = true` and `reviewedTransfer = true`. Caudra also validates workspace identity and the [required live capabilities](/docs/remote-workspaces/#prepare-the-server), including file change records, reviewed publication and the complete operation lifecycle, before attachment. Doctor reads provider metadata but does not boot-test an image.

Current persisted shapes are sandbox configuration and instance-store version `1`, remote workspace binding version `2`, remote operation journal version `5`, and transfer journal/archive version `3`. File-only version `2` transfer records remain readable and are upgraded on a journal write. Existing version `2` archive pages remain readable. Other incompatible journal versions are refused. Lifecycle intents require explicit postcondition fields for their action: the requested policy and revision, or the requested lease with a minimum deadline when that lease is finite. Directory recovery metadata is required. Incompatible configuration, remote bindings and incomplete intents fail without rewriting their state. Inspect unresolved effects with the originating build before adopting a current workspace. Existing local embedded sessions still load, including sessions without a stored workspace binding.

## Configure and connect

1. Have the operator prepare the daemon and a compatible template. Caudra does not install libvirt, start the daemon, or change host permissions. See [operator constraints](#operator-constraints).
2. Save a lifecycle key with `caudra auth sandbox set local`, using its hidden prompt. For a new owner namespace, `caudra auth sandbox generate local` generates and saves a key without printing it. `set local --stdin` accepts a secret source through stdin. `caudra auth sandbox list` lists names, and `caudra auth sandbox delete local` removes the credential, not any VMs.
3. Open `/sandbox providers`, create the provider, and reference `sandbox-api:local`. Save it, then use Doctor. Select a compatible image and create a profile in `/sandbox profiles`. Network and Transfer policies are reusable records reached from Profiles. The [configuration example](#configuration-schema) shows the exact fields.

For a saved provider `local`, profile `rust`, and new instance name `dev`:

```bash
caudra sandbox doctor --provider local --local
caudra sandbox create dev --profile rust
caudra sandbox attach dev
caudra --sandbox dev
```

Doctor performs authenticated discovery and catalog reads. `--local` also checks whether `/dev/kvm` exists and is readable and writable. It does not test libvirt launch authorization or run a guest probe. Create allocates the VM, waits until it is ready, and verifies Workcell. When verification fails, Caudra keeps the record so you can inspect it.

The CLI `attach` command verifies a saved instance and prints its record. It does not open the TUI. `--sandbox dev` starts a session on that exact instance and never creates a replacement. It works for the TUI, `--print`, SDK stream mode and ACP, and cannot be combined with `--workcell-*` selectors.

To save an existing provider instance as borrowed:

```bash
caudra sandbox list --provider local
caudra sandbox attach borrowed --provider local --instance INSTANCE_ID --cwd .
caudra --sandbox borrowed
```

Borrowing verifies identity without taking ownership of the disk. Create and Attach copy no files. The TUI Create form can name an optional initial-seed root. Caudra passes it to the workbench Transfer view after you attach to the created sandbox yourself. Upload still requires comparison, review and approval.

### Resume a conversation or VM

```bash
caudra --session SESSION_ID
caudra --continue
caudra --sandbox dev --sandbox-resume --session SESSION_ID
```

`--session` restores the saved sandbox source before resolving Workcell. `--continue` can recover the last saved sandbox source for the client directory. This applies only to resume. A fresh run does not default to that sandbox. A paused VM requires explicit approval through `--sandbox-resume` or a separate `sandbox resume` command. Conversation resume and cold-boot VM resume are different operations.

Caudra validates the original authority, principal, workspace generation and cursor. Missing records, changed identity or an unavailable provider stop resume. Caudra never substitutes a new VM under old history. Resuming a sandbox session also needs `experimental.sandboxes`. Without it, resume fails with an error, never falls back to local execution, and leaves the session intact. SDK `--fork-session` forks the history only. It does not recover the source sandbox. See [Sessions](/docs/sessions/) for transcript and [file revert](/docs/sessions/#file-revert) behavior.

## Configuration schema

Managed configuration lives in user-global `sandboxes.toml`, beside `caudra.toml` and `workcell.toml`. It is separate from model-provider `providers.toml` and direct Workcell endpoint profiles. The default Linux path is `~/.config/caudra/sandboxes.toml`. [Debug builds and namespaces](/docs/configuration/#directory-layout) can select a different directory.

The file uses `version = 1` and `[sandbox.providers.NAME]`, `[sandbox.networks.NAME]`, `[sandbox.transfers.NAME]`, and `[sandbox.profiles.NAME]`. Caudra rejects unknown fields, unsupported versions and dangling references. The file must be a regular file that you own, with no group or other access and no symlink components. A save checks the previous file revision, so it does not overwrite concurrent edits.

Replace the endpoints, resource values and template ID with your provider's values. A profile names a template ID rather than a revision. Each create launches the revision that the provider catalog currently lists for that ID.

```toml
version = 1

[sandbox.providers.local]
kind = "e2b-libvirt"
api_endpoint = "http://127.0.0.1:3000"
proxy_endpoint = "http://127.0.0.1:49983"
credential_ref = "sandbox-api:local"

[sandbox.networks.rust]
enforcement = "required"
tls_mode = "sni-only"
domains = ["github.com", "*.githubusercontent.com", "index.crates.io", "static.crates.io"]
cidrs = []

[sandbox.transfers.source]
respect_gitignore = true
initial_seed = "ask"
delete_extraneous = false

[sandbox.profiles.rust]
provider = "local"
template = "caudra-rust"
cpus = 4
memory_mib = 4096
disk_gib = 20
cwd = "."
network = "rust"
transfer = "source"
persistent = true
running_ttl_seconds = 3600
on_exit = "detach"
```

<!-- caudra-docgen:sandbox-records -->

#### `[sandbox.providers.NAME]`

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `kind` | string | required | The provider type. `e2b-libvirt` is the only one |
| `api_endpoint` | string | required | The origin of the lifecycle API: HTTPS, or HTTP on a numeric loopback address, with no path, credentials, query, or fragment. Caudra refuses `http://localhost` |
| `proxy_endpoint` | string | required | The origin of the sandbox proxy, with the same rules as `api_endpoint` |
| `credential_ref` | string | required | The lifecycle API key, as `sandbox-api:NAME`, not a Workcell `credential:NAME`. `caudra auth sandbox generate NAME` or `caudra auth sandbox set NAME` saves it |

#### `[sandbox.networks.NAME]`

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enforcement` | string | required | `required` enforces the lists below, so empty lists deny all traffic. `off` enforces nothing, and then both lists must be empty and `tls_mode` must stay `sni-only` |
| `tls_mode` | string | `sni-only` | `sni-only` or `mitm` |
| `domains` | string[] | `[]` | Domains the sandbox may reach, such as `github.com` or `*.githubusercontent.com` |
| `cidrs` | string[] | `[]` | Address ranges the sandbox may reach, such as `10.0.0.0/8` |

#### `[sandbox.transfers.NAME]`

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `respect_gitignore` | bool | `true` | Leave out the files that `.gitignore` ignores |
| `initial_seed` | string | `ask` | `ask` offers to copy the project into a new sandbox, and `none` skips the offer. Later transfers work either way |
| `delete_extraneous` | bool | `false` | Only `false` works, because Caudra never deletes files on its own |
| `exclude` | string[] | `["**/.git/**", "**/.env*", "**/target/**", "**/node_modules/**", "**/.venv/**", "**/.ssh/**", "**/.aws/**", "**/.caudra/**", "**/*.pem", "**/*.key"]` | Relative globs of paths never to copy. A list you set replaces the one shown. A glob cannot start with `/` or `!`, or hold `.`, `..`, `\`, or `:` |

#### `[sandbox.profiles.NAME]`

| Field | Type | Default | Min | Description |
|-------|------|---------|-----|-------------|
| `provider` | string | required | - | The name of a [sandbox.providers.NAME] record |
| `template` | string | required | - | A template ID from the provider catalog. Each launch uses the revision the catalog lists at that time |
| `cpus` | integer | required | 1 | Virtual CPUs |
| `memory_mib` | integer | required | 1 | Memory in MiB |
| `disk_gib` | integer | required | 1 | Virtual disk size in GiB. It reserves no host space |
| `cwd` | string | required | - | The working directory, relative to the Workcell root, where `.` is the root itself |
| `network` | string | required | - | The name of a [sandbox.networks.NAME] record |
| `transfer` | string | required | - | The name of a [sandbox.transfers.NAME] record |
| `persistent` | bool | `true` | - | Keep the disk when the sandbox pauses or its lease ends. Only a persistent sandbox can pause |
| `running_ttl_seconds` | integer | required | - | Seconds the sandbox may run before its lease ends. `0` never ends, which needs a provider without a lease cap |
| `on_exit` | string | `detach` | - | What happens to the sandbox when Caudra exits. `detach` is the only value |
| `shell_env` | table | pass everything | - | Guest variables forwarded to shell commands in this sandbox, resolved inside the guest: pass takes names, NAME_* or *, and set takes literal non-secret values. Workcell's own settings, Bash startup names, and proxies are never forwarded |

`caudra config example sandboxes` prints every `sandboxes.toml` key with its default, all commented out. [Reference configs](/docs/reference-configs/#sandboxes-toml) shows the same text.

<!-- /caudra-docgen:sandbox-records -->

Without `exclude`, the built-in transfer defaults above apply, and an array you supply replaces them. The protected-path checks are separate and still apply with `exclude = []` or with gitignore handling off.

CPU count, memory MiB, disk GiB and TTL must fit discovered provider limits and template minimums. A TTL of `0` fits only a provider without a lease cap. Unsupported architecture, topology, TLS or persistence is refused before creation. Disk size is virtual capacity. It does not reserve host space or promise that the guest filesystem is resized. Save can validate configuration offline, but launch compatibility remains unverified until discovery succeeds.

### Saved defaults versus effective state

The manager separates field drafts, saved configuration and live instance state. Applying a field changes the draft. Saving changes future launch defaults. It does not change the running VM, apply network rules, transfer files or rebind the conversation.

Each instance keeps a resolved launch snapshot, including provider, profile, network and transfer revisions and the template revision they launched from. Instance details show saved-default drift separately from the live descriptor. A live lease or network change requires its own reviewed conditional action. Editing a shared policy affects future launches, and deleting a profile does not delete its instances. Existing owned instances use their launch-time transfer policy. Borrowed instances use the default transfer policy.

Configuration Import replaces the draft only after validation. Export contains configuration and credential references, without secret values or live instance IDs, and saves to a new private file rather than overwriting one. Absolute client transfer roots are not reusable profile fields.

## TUI manager

`/sandbox` and `/sandbox status` open Instances. `/sandbox profiles`, `/sandbox images`, and `/sandbox providers` select the other views. `/sandbox doctor` opens Providers, where Doctor is an explicit action. These open manager views. Not every CLI action has a slash command.

Use `1` through `4` to switch views outside text fields, `/` to search, and Enter to inspect or edit. Tab moves focus without inserting a tab. F2 selects references. Ctrl+Enter applies a configuration form to the draft or opens a live-action review. Ctrl+S validates and saves configuration. Navigating away with unsaved changes offers Save, Discard or Keep editing, with Keep editing selected. A file conflict preserves the draft and offers Compare, Reload or Save as a new file.

From the list or detail action context:

| View | Actions |
|------|---------|
| Profiles | `n` New, `d` Duplicate, Delete stages profile deletion, `g` Network policies, `t` Transfer policies, `v` Create VM |
| Instances | `a` Attach, `u` Resume, `p` Pause, `e` Extend, `g` Network, `r` Reconcile, `z` Cancel create, `f` Acknowledge failure, `d` Detach, Delete reviews disk deletion |
| Providers | `h` Doctor, `k` lifecycle credential editor |
| Images | `i` Import, `b` Build, `g` GC, `l` offline Inspect |

VM Running and Workcell Ready are separate states. Ready requires this runtime's authenticated Workcell connection. Instance details also show lease and disk-retention deadlines, ownership, blockers and last-known versus live state.

Live reviews bind to the displayed identity and revision. Enter alone does not accept their default Keep choice. Changing sandbox authority waits for agents, Workbench operations, workflows and permission requests to settle, and refuses unsaved editor or composer drafts. Attach saves and closes the old runtime before opening a fresh session on the verified target. It does not carry old history or grants across authority boundaries.

A control action on the current sandbox first saves, quiesces and detaches that runtime. Pause, Delete, Detach and failure acknowledgement leave it detached. A failed control also leaves it detached and recoverable, without switching tools to the host. Other runtime holders can still block the action.

Closing the manager does not cancel an accepted lifecycle or image operation. Cancel create is a separate action and can race completion. File transfers live in the [workbench Transfer view](/docs/workbench/#transfer). Leaving that view requests cancellation and waits for worker cleanup. You edit transfer policies in Profiles.

## Images and template catalog

Images are immutable catalog revisions that the daemon owns. Details show architecture, resource minimums and defaults, network topology, image digest, Workcell metadata, guest roots when disclosed, and visible instance references. Importing a newer revision of a template ID changes what the next create launches, with no profile edit. Existing disks keep the revision they launched from. Create checks the current revision, then sends the template ID with that revision as the expected revision. If the catalog moves in between, the daemon refuses the create rather than launching an image Caudra did not check. Create never sends a client host path.

Import and Build use typed forms. Import takes a host qcow2, expected digest, template metadata and an expected current catalog revision. Leave that revision empty only for a new template ID. F2 opens a host qcow2 picker, separate from the remote project picker. Selecting a file runs nothing. F4 prepares a separately approved `qemu-img` probe using the selected source and trusted executable. The probe hashes the image and checks bounded format, backing-chain and virtual-size metadata. It is not a boot or guest-integrity test. Changing the source, digest or executable requires another probe before TUI Import.

Build offers the fixed `base`, `egress` and `caudra` recipes. Its fields name the scripts directory, source template revision where needed, binary paths and expected recipe and binary digests. F3 cycles typed choices. The forms also show Workcell protocol and features, resources and guest CA assertions. For advanced Import or Build input, a raw JSON override is available. Validation and approval still apply to it.

These are trusted local administration operations, restricted to a numeric-loopback provider. Supply absolute helper, `qemu-img`, database and catalog paths. Ctrl+Enter previews the exact helper arguments, stdin, working directory and fixed environment. Approving trusts those host executables and build inputs. Build can use network and disk through the selected recipe. Caudra accepts no arbitrary shell fragment and passes no inherited project environment.

The provider daemon must be offline, because the helper takes exclusive locks on the database and catalog. Stop your own daemon separately with the operator's procedure. Caudra never stops a third-party daemon or silently invokes sudo. Import copies the image into managed storage so overlays do not depend on a mutable source file. GC is explicit and refuses referenced revisions. Public HTTP catalog APIs do not accept host paths.

For an already prepared strict admin request file:

```bash
caudra sandbox images --provider local --request image-request.json
caudra sandbox images --provider local --request image-request.json --yes
```

The first command only previews. The second runs the approved offline helper. The request's `helper` has `executable`, `qemu_img`, `database`, and `catalog_dir`, and its `operation` has `action` (`import`, `build`, `inspect`, or `gc`) plus `input`. Import and Build inputs use camelCase fields. These schemas differ from `sandboxes.toml`. The TUI forms build them, so you do not write them by hand.

## Shell environment

Shell commands in a sandbox run in the guest, so they receive the guest's variables rather than yours. Each profile chooses which ones:

```toml
[sandbox.profiles.dev.shell_env]
pass = ["*"]
set = { RUST_LOG = "info" }
```

- `pass` takes exact names, `NAME_*` prefixes, or `*`. A profile without a `shell_env` table forwards everything the guest allows, as if it said `pass = ["*"]`.
- Values come from the guest's own environment. Caudra sends the guest names only, never a value from your machine, so your credentials stay on the client.
- `set` holds literal values, kept as written. Caudra refuses an `{env:NAME}` reference, a name that looks like a credential, a proxy variable, a name that decides how Bash starts, and any `WORKCELL_*` or `SEARXNG_*` name. A secret belongs in the image.
- The guest's Workcell never forwards its own settings or credentials, whatever `pass` says. This covers every `WORKCELL_*` and `SEARXNG_*` name, every variable it read at startup, its env file, and the proxy variables, which already reach commands from the guest. Its bearer token is one of them, so a command cannot call the guest's tools around your permission rules.
- The image sets a ceiling with `WORKCELL_MCP_SHELL_ENV_CEILING`, and `pass` only reaches names inside it. A guest Workcell without a ceiling forwards nothing extra, and `/env` says so.

`/env` shows a Sandbox tab in a sandbox session. It lists the guest's variables with their values masked, marks the ones its Workcell withholds without showing their values, and edits the profile. A change applies to the session from the next shell command and is saved to the profile for later attaches. The values it shows are kept only while the modal is open and are never given to the model.

`[agent.shell_env]` in `caudra.toml` applies to [local sessions](/docs/cli/#forwarding-more-variables) only.

## Network policy

The Workcell proxy carries workspace traffic between client and guest. Guest egress policy controls the guest's outbound traffic. Neither changes the route of Caudra's client-side model requests.

`required` enforcement must match both the provider and image topology. There is no fallback to unrestricted networking. `off` allows unrestricted networking. You choose it explicitly, and only compatible providers support it. The sample allowlist is a starting point. It does not cover every package registry or CDN.

Domain rules are hostnames or leading wildcard subdomains, not URLs. CIDRs describe address ranges. Policy has no port, HTTP path or method fields. Wildcards widen the permitted subdomains, and client rules cannot relax operator blocks on private or metadata destinations.

With `sni-only`, TLS passes through and the proxy matches visible hostnames. End-to-end payload encryption and certificate pinning keep working. `mitm` terminates TLS and can break pinning. MITM requires discovered provider support and an explicitly reviewed image `guestCA` capability. An egress topology alone does not show that the guest CA is ready. The fixed build recipes do not provision that CA and refuse a claim that they do. Prepare a compatible image separately and import it.

Current e2b-libvirt reports `liveTlsModeChange = false`. Same-mode allowlist changes are supported, but changing an existing instance between SNI-only and MITM is refused. Changing the saved profile cannot bypass this restriction.

Instances show the saved policy revision and a separately confirmed effective revision. Unavailable or unconfirmed effective state is not proof that proposed rules are active. To test or apply a live policy, use the instance Network form, or a strict JSON file containing `{"mode":"sni-only","domains":["github.com"],"cidrs":[]}`:

```bash
caudra sandbox network dev --policy policy.json --test github.com
caudra sandbox network dev --policy policy.json --apply --yes
```

This JSON uses `mode`, not the TOML `tls_mode`/`enforcement` fields. Test evaluates rule matching only. It does not resolve DNS or probe connectivity. Apply checks the reviewed execution and revision and leaves saved profiles unchanged. F4 in the Network form performs the same rule-only test.

## Reviewed file transfers

Connecting to a sandbox mirrors no files. Choose an existing absolute client directory and an existing Workcell-root-relative remote directory for each link. The remote root is independent of the agent's current cwd. `.` means the exposed Workcell root, not the guest filesystem root. Remote paths use forward slashes and cannot be absolute or contain `..`. Do not select a home directory when you intend to export one project. Caudra refuses a local root that contains its persistent state directory, so recovery records stay outside the transfer tree.

| Action | Effect |
|--------|--------|
| Compare | Read bounded inventories and file identities on both ends. Writes nothing to either workspace. |
| Seed | Copy selected local-only regular files to absent remote destinations. Never replaces an existing file. |
| Push | Copy selected local files, creating or conditionally replacing remote files. |
| Pull | Copy selected remote files into the client root. Pull authorizes them separately and publishes them conditionally. |

The review binds both roots, the authenticated remote authority, file revisions, content digests and filters. Read and export permissions come from the policy of the selected local root, rather than from the active conversation's unrelated local or remote project. Caudra rechecks root identity, including the device and inode of the canonical local directory. It rejects a root with a protected canonical ancestor, so selecting a subdirectory of a credential store does not bypass exclusions.

Transfers handle regular binary and text files with content and executable-bit metadata only. They do not follow symlinks, cross mounts or nested repositories, or copy devices, sockets, FIFOs, ownership, setuid bits, ACLs or xattrs. Protected names include `.env*`, repository metadata, credential stores and `.caudra` anywhere in the path. Gitignore and configured excludes add filtering, not authorization. The inventory includes hidden files. These checks match names and do not detect secrets by content, so a secret under an ordinary source filename is not caught. Review every export.

Copying empty directories requires negotiated directory-publication support on both ends. Caudra reports unsupported directory effects rather than replacing them with shell commands or placeholder files. New directories use safe publisher defaults and do not copy source ownership or extended attributes.

Selecting a remote workspace does not authorize arbitrary host writes. Compare and preview can ask for native read permissions. Execute consents to the displayed plan, then checks native permissions on both ends, including actual destination and new-parent effects. Normal deny rules still apply. Approving a transfer does not give pulled files configuration or workflow trust.

### TUI transfer review

Attach to the sandbox, open `/workbench`, and select Transfer or press `Ctrl+X 4`. Choose both roots and Compare. The local and sandbox panes show one aligned tree with change marks, file and folder selection and read-only diffs. See [Transfer](/docs/workbench/#transfer) for the layout and keys. Upload maps to Push and Download maps to Pull. An initial-seed handoff uses create-only Seed semantics.

`I` turns gitignore filtering off for the current Transfer session and compares again. Protected names and configured excludes still apply. The choice is not saved, and the filter digest binds it into the review, so a review made under one choice becomes stale under the other.

A large tree can stop at a scan limit, such as the Workcell inventory cap of 4,096 entries. Folders that were listed still compare by content. Entries seen on one side only stay undetermined while either side is partial, and review requires a complete comparison. When the cap truncates a side, reported as `WorkcellIncomplete`, Workcell cannot inspect that side, so file diffs are refused as well. Compare a smaller folder to review those entries or open their diffs. If one large folder is never transferred, add it to `exclude` in the profile's [transfer record](#configuration-schema). The inventory then lists that folder without walking its contents, so it no longer uses up the cap.

The review lists new files, overwrites and directory effects, including selected empty directories. Text diffs use bounded prefixes and mark truncation. Binary previews report size and digest. A truncated overall review cannot be executed until you select fewer entries. Changed roots, filters, source or destination revisions, or instance state require a fresh review. Unsaved Caudra editor buffers stop a transfer from starting, and ordinary editing stays blocked until the transfer worker closes and drains. Caudra cannot inspect buffers in other editors, so save or close them separately.

### Exact CLI commands and prompts

Replace `/home/alice/code/app` with your existing client project. The examples select files relative to the two roots, not globs:

```bash
caudra sandbox transfer compare dev --local-root /home/alice/code/app --remote-root .
caudra sandbox transfer seed dev --local-root /home/alice/code/app --remote-root . --select Cargo.toml --select src/main.rs --dry-run
caudra sandbox transfer seed dev --local-root /home/alice/code/app --remote-root . --select Cargo.toml --select src/main.rs
caudra sandbox transfer push dev --local-root /home/alice/code/app --remote-root . --select src/main.rs
caudra sandbox transfer pull dev --local-root /home/alice/code/app --remote-root . --select output/result.bin
caudra sandbox transfer reconcile dev --local-root /home/alice/code/app --remote-root .
```

Repeat `--select` for each exact file. Caudra selects no file for you, and transfer has no `--yes` flag. `--dry-run` builds a review without publishing, but read permissions still apply. Files that differ are conflicts for you to review. Caudra never picks the newest mtime as the winner. The plan lists missing parent directories as effects rather than creating them silently.

The command emits JSON lines for `permission`, `comparison`, `plan`, `progress`, and `result` events. In a terminal, answer each permission with `allow`, `deny`, or a displayed `allow_option` response. At the plan prompt, type the exact emitted `plan_id`. This consents to that plan only and grants no wider permission.

A `progress` event carries a structured `detail` whose `kind` is `Phase` (with `path`, `phase` and `side`, which is null outside scanning), `Planned` (with `digest` and `files`), `Settled` (with `operation_id`, `path` and `outcome`) or `CleanupDeferred` (with `operation_id`).

The `comparison` event lists one row per path below the roots and has no row for the root itself. `excluded` names why a row is excluded: `Protected`, `Pattern` or `Gitignore`. `unlisted` marks a folder that a limit or listing error left unlisted or partly listed, even when its row is `Equal`. A truncated Workcell snapshot (`WorkcellIncomplete`) marks no folder. `scan.local` and `scan.remote` report each side as `unsupported` plus a list of `limits`, such as `Entries`, `Depth`, `WorkcellIncomplete` or `ListingFailed`. `complete` is true only when both sides are supported and have no limits. While either side is partial, rows present on one side only are `Incomplete` rather than `LocalOnly` or `RemoteOnly`.

Non-terminal stdin requires `--json-input`, even for Compare or Reconcile. A controller must read the emitted requests and send one JSON reply per line, using their actual IDs:

```json
{"request_id":"ID_FROM_PERMISSION_REQUEST","answer":"allow"}
{"confirm_plan":"ID_FROM_PLAN_EVENT"}
```

Permission prompts can occur before and after plan consent. EOF, an invalid reply, or a mismatched reply counts as a denial, so nothing runs unattended. The plan ID from an earlier dry run does not approve a new invocation.

### Partial outcomes and recovery

Caudra journals each publication before its effects and settles it per operation. Inspect result IDs, operation IDs, stopped reasons and deferred cleanup. A later conflict, cancellation or connection loss does not undo earlier confirmed files or directories. Uploaded staging bytes alone are not a published file.

Use Reconcile in Transfer or `sandbox transfer reconcile` with the original roots to query recorded publication status. It does not resend uploads or publications. Records from other roots or authorities stay visible for recovery, and Caudra does not reconcile them against the wrong workspace. Unknown outcomes stay blocked. Matching current bytes alone do not prove whether an uncertain operation ran. Once recovery settles, Compare again and review any remaining work as a new plan.

Keep the persistent client transfer journal and its archive pages. They retain operation receipts and last-confirmed transfer bases across restarts. Do not delete them to bypass recovery blocks. There is no transfer-specific force-acknowledgement command.

Transfers never delete destination-only files. There is no bidirectional mirroring, transfer on exit, rollback or whole-project undo. `RollbackCoverage` is `None`. Publication is not atomic across multiple files, and replacement is not an atomic compare-and-swap against arbitrary external writers. Keep other writers out of the destination while transferring. [File revert](/docs/sessions/#file-revert) is a separate feature and does not back up transfers.

## Lifecycle controls and failure recovery

```bash
caudra sandbox list
caudra sandbox inspect dev
caudra sandbox extend dev --lease-seconds 3600
caudra sandbox pause dev
caudra sandbox resume dev --lease-seconds 3600
caudra sandbox detach dev
```

`list` shows saved records. `list --provider local` reads owner-scoped live instances. `inspect` has the alias `reconcile` and queries recorded operations rather than replaying them. `--lease-seconds 0` asks for a lease with no expiry. Extend cannot shorten a lease. Pause requires an owned persistent instance. Pause and Resume preserve its filesystem, but Resume cold-boots and does not restore processes or RAM. Exiting Caudra detaches without pausing or deleting the VM. The explicit `detach` command marks the local record detached and leaves the VM and disk alone.

Destructive and recovery actions have separate commands:

```bash
caudra sandbox cancel dev
caudra sandbox acknowledge-failure dev
caudra sandbox delete dev --yes
caudra sandbox delete borrowed --destroy-borrowed --yes
```

Cancel applies only to an in-progress create, and can delete that create's VM and disk. A successful create requires Delete instead. Deleting a borrowed record without `--destroy-borrowed` only detaches it. Resume, Cancel, Acknowledge failure and disk deletion prompt unless you pass their `--yes` flag. That flag does not bypass identity, lease or recovery checks.

After a lost create reply, preserve the reserved name and run Inspect. Unknown or expired operation history is not evidence that no VM exists. Do not issue a replacement Create or discard the saved record. Persistent disks can remain after failed creation or readiness checks.

Pending lifecycle intents block attachment until Caudra confirms their postconditions or you acknowledge an applicable failure. `acknowledge-failure` displays the requested intent and last observed state, then records failure acknowledgement. It does not send a retry, cancel the request, claim the intended change succeeded or prove that the VM is safe. Use it only after inspecting the actual provider state. It is not a way to forget an unknown create.

Lifecycle Inspect, transfer Reconcile, and `/remote reconcile` have different journals. Use [remote recovery](/docs/remote-workspaces/#recovery-commands) for uncertain model-tool mutations, and transfer recovery for publication outcomes. Do not substitute `/remote acknowledge` for a transfer result.

### Leases and disk retention

e2b-libvirt treats the running lease and paused-disk retention separately. Persistent disks use their create-time retention policy, seven days by default. An operator-configured zero max-age means indefinite paused retention, while a null deadline means no current retention deadline. Inspect the live descriptor and instance details instead of treating `persistent = true` as unlimited storage. Nonpersistent instances do not retain their disks on expiry.

Expiry stops a persistent VM even if the guest cannot flush. It records an unclean pause and keeps the disk under its retention policy. Unflushed data can be lost. An explicit pause can refuse when the flush fails. Workcell proxy access ends with the running lease, even while a client conversation is still open.

A running command does not extend the lease. A shell call can run for up to six hours, so extend the lease before a long job starts. Expiry stops the VM and the command with it.

The daemon retains create-operation history while the instance record exists and for 24 hours after removal or a failure before insertion. Its 4096-entry operation journal refuses new work rather than evicting history early. Unknown or pruned history returns `history_unavailable` with an unknown outcome. Database loss, rollback or clock problems need recovery by the operator. Do not retry blindly.

### Leases with no expiry

A lease of `0` has no expiry. The VM keeps running, and keeps using host CPU, memory and disk, until it is paused or deleted. That includes the time after Caudra exits. Instance details show its lease deadline as `none (runs until paused or deleted)`.

The operator opts in by starting the daemon with `E2B_LOCAL_MAX_TIMEOUT=0`, which removes the lease cap. Discovery then reports `maxLeaseSeconds` as `0`. A daemon with a cap refuses a lease of `0`, and Caudra checks the cap before it sends anything. Persistent and non-persistent instances follow the same rule.

Extend never shortens a lease. Extending to `0` removes the expiry of a running instance. Caudra refuses a finite Extend on an instance that has no expiry, before any request. To give a persistent instance a finite lease again, Pause and then Resume with the lease you want, or use Restart from the manager. A non-persistent instance cannot pause, so it runs until you delete it.

The E2B-compatible API stays finite. Its timeouts must be positive, and it lists an instance with no expiry with `endAt` set to `9999-12-31T23:59:59Z`. An E2B set-timeout call replaces that lease with the finite timeout it gives.

## Operator constraints

- The current provider is e2b-libvirt on a Linux KVM/libvirt host. `/dev/kvm` access and successful domain enumeration do not establish permission to launch. Use one daemon per libvirt namespace and its existing lock. Do not start a second daemon per profile.
- Lifecycle API keys are owner namespaces, not a registered-key admission system. Keep the listener inaccessible to untrusted clients and guests. HTTPS alone does not control admission. The separately configured Workcell proxy origin is a trust boundary, and Caudra holds its sandbox bearer in memory. The daemon's bearer lasts across sandbox resumes and is not an execution-scoped, individually revocable attach credential.
- Catalog instances cold-boot (`warmStart: false`). Resource requests are bounded by template minimums and operator maxima. Resume reuses the recorded image/resources and can refuse if current operator limits no longer permit them. Immutable backing images must remain available for dependent disks.
- Enforced slirp egress needs the matching image and host relay setup. The current e2b-libvirt relay requires the operator's session libvirt configuration to disable QEMU's seccomp sandbox, which reduces defense in depth. Caudra does not make that change or restart libvirt. Review this deployment tradeoff before using enforced mode.
- Built-in image recipes do not install a MITM guest CA or support arbitrary custom guest layouts. Imported images can declare reviewed capabilities, but those assertions and metadata probes do not replace live Workcell validation.
- Reviewed transfers currently require the Unix local-root/publication implementation. Caudra makes no transfer guarantee for Windows hosts. End-to-end Workcell tests do not establish real KVM lifecycle or offline-image-build acceptance. Verify those separately for the operator's deployment.
