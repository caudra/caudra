---
title: "Integrations"
description: "Review pull requests on GitHub, GitLab, Gitea, Forgejo, and Codeberg, and find their issues and Jira issues in the Caudra web UI."
---

Integrations let you review pull requests and [send issues to a session](#issues) in the [web UI](/docs/serve/web-ui/). The agent can use your connections through the `code` tool's [`integrations` module](#agent-access), and [apps](/docs/apps/#connections) can use them too. Neither sees the connection's token.

| Service | Issues | Code review | Clone and publish |
| --- | --- | --- | --- |
| [GitHub](#github) and GitHub Enterprise Server | Yes | Pull requests | Yes |
| [GitLab.com](#gitlab) and self-managed GitLab | Yes | Merge requests | Yes |
| [Gitea, Forgejo, and Codeberg](#gitea-forgejo-and-codeberg) | Yes | Pull requests | Yes |
| [Jira Cloud](#jira) | Yes | No | No |

This page uses *pull request* for both kinds. On GitLab, the controls say *merge request* and numbers start with `!`, as in `!7`.

## Connect a service

The [Integrations page](/docs/serve/web-ui/#server-pages) at `/hub/integrations` lists connections by service.

1. Open `Settings` > `Manage` > `Integrations` or run `Open Integrations` from the command palette.
2. Select `Add connection` on the service card.
3. Enter the host and credentials. `Create a token` opens the service's token page.

| Service | Host | Token requirements |
| --- | --- | --- |
| GitHub | `github.com` or a GitHub Enterprise Server host | Personal access token with repository read access and, for reviews and merges, write access to pull requests and issues |
| GitLab | `gitlab.com` or a self-managed host | Personal access token with `api`, or `read_api` for reading merge requests and issues only |
| Gitea and Forgejo | Your server, such as `git.example.com` | Read and write repositories and issues, read your user and organizations |
| Codeberg | `codeberg.org` (fixed) | Same as Gitea and Forgejo |
| Jira | Your site, such as `your-team.atlassian.net` | Atlassian account email and API token |

For GitHub and GitLab, choose `Token` to paste a token. Caudra hides or disables GitHub actions when you lack the corresponding permission. On GitLab, `Create a token` fills in the name `Caudra` and scope `api`.

To use a CLI login instead, sign in on the server machine first. Caudra asks the CLI for a token on each call without saving it. With OAuth, `glab` renews expired tokens.

| Login | Run first |
| --- | --- |
| `Use this machine's gh login` | `gh auth login` or `gh auth login --hostname <host>` |
| `Use this machine's glab login` | `glab auth login --hostname <host>` |

Caudra checks the credentials before it saves the connection.

- For Gitea and Forgejo, Caudra also checks which product the server runs. It refuses a Forgejo server connected as Gitea with `This server runs Forgejo. Connect it as Forgejo`, and the reverse with `This server runs Gitea. Connect it as Gitea`.
- A host has one connection. Connecting it again with the same service replaces it. To connect a host as another service, disconnect it first.
- Opening the integrations page checks every connection again, and each shows `Checking…` until it answers.
- In a connection's `⋯` menu, `Recheck` tests it, and `Disconnect` deletes it and its credentials.
- When a check fails, the connection says why and offers `Recheck` beside the reason.

## Pull requests

Pull requests appear in the `Changes` panel when the current worktree has a remote on a connected host that has pull requests. Caudra reads the host and repository from the fetch URL of the branch's upstream remote, or from `origin`.

- The current branch's pull request shows at the top with its state, checks, and review decision.
- `Pull requests` lists the repository's pull requests, filtered by open, closed, or all. `All pull requests` opens the [search tab](#search-pull-requests).
- `Pull requests` in the command palette opens the search tab too.

A pull request opens in a [center tab](/docs/serve/web-ui/#center-tabs) named after its number and title. The tab refreshes when the window gets focus and automatically while visible. The header shows the author, the base and head branches, `Open on the web`, `Add to` a session, `Check out`, and the reviewers and labels.

| Section | Shows |
| --- | --- |
| `Conversation` | The description, comments, and reviews in order, with a box to add a comment |
| `Checks` | Check runs and commit statuses with their results and links |
| `Files` | The changed files. Expand a file to see its diff |

In `Files`:

- Each review thread appears in the diff below the line it comments on, and a collapsed region around that line opens.
- Outdated threads, and threads on lines the diff does not show, appear under the diff and start collapsed.
- You can reply to a thread, resolve it, or reopen it.
- A binary file shows the same view as a binary diff in [Files and Changes](/docs/serve/files/), with its bytes fetched through `caudra serve`. PDFs from a pull request show no preview.

To review a pull request:

1. Point at a diff line or focus its gutter button with `Tab`. Select `+` to open a comment box below the line. To cover a range, hold `Shift` and select `+` on a second line on the same side.
2. Add line comments. The tab shows unsent comments in the diff until you submit or discard them.
3. Submit them as one review with `Approve`, `Request changes`, or `Comment`. GitHub accepts only `Comment` on your own pull request.

`Add to` and a session's title puts a pull request, a review thread, or a failed check into that session's message box as text. Its chevron picks another session, as [Add to a session](/docs/serve/composer/#add-to-a-session) describes, and Caudra remembers the choice for each pull request, thread, and check.

### Edit, comment, and react

If you may change the pull request, you can edit its title and description.

| To | Do |
| --- | --- |
| Edit the title | Select the pencil beside it. `Enter` saves and `Escape` cancels |
| Edit the description | Select `Edit description`, which has `Write` and `Preview` tabs. `Ctrl+Enter`, or `Cmd+Enter` on macOS, saves it |
| Tick or clear a task-list item | Select its checkbox in the description. The description saves at once |
| Change your own comment | `Edit comment`, or `Delete`, which asks you to confirm |
| React | Toggle a reaction on the description, comment, or review. `Add a reaction` offers eight choices shared by GitHub and GitLab |

### Reviewers and labels

`Reviewers` and `Labels` under the header list the pull request's reviewers and labels, and you can change them there.

| Control | What it does | Needs |
| --- | --- | --- |
| `Change reviewers` | Searches people and teams with repository access | Write access |
| `Change labels` | Lists repository labels | Triage access |

- Select a reviewer to request a review or select a requested reviewer again to withdraw it. Each ring shows approval, requested changes, a comment, or no review yet.
- Select a label to add or remove it. Apply labels beyond the list limit on the service.

### Viewed files

Each file in `Files` has a `Viewed` checkbox, and the top of the list counts the files you viewed.

- Marking a file collapses it.
- Hold `Shift` and select a checkbox to mark every file between it and the one you marked last.
- A file that changed after you marked it shows `Changed`.

On GitHub, the marks are GitHub's own, so they match what GitHub shows. GitLab, Gitea, Forgejo, and Codeberg keep no marks that Caudra can reach, so Caudra keeps them itself for each connection. The service does not show them, and `Disconnect` deletes them.

### Merge

`Merge method` offers the methods the repository allows, and Caudra remembers the last one you used in each repository. `Merge pull request` opens a dialog where you edit the commit title and message, unless the method is rebase. `Merge` in the dialog merges the pull request.

Caudra sends the head commit the tab showed, so the service refuses the merge if someone pushed since then. The tab then shows the refusal and loads the pull request again.

The arrow beside the merge button offers `Merge now`, `Enable auto-merge`, and `Disable auto-merge`. Auto-merge merges with the chosen method once the required checks and reviews pass. When the repository merges through a merge queue, Caudra adds the pull request to the queue through auto-merge.

A closed pull request shows `Reopen pull request` in place of the merge button, and a draft shows `Ready for review`. Both follow your permissions on the repository, as the actions in `More actions` do.

### More actions

`More actions` (`⋯`) at the end of the merge row holds the rarer actions.

| Action | What it does |
| --- | --- |
| `Convert to draft` | Turns an open pull request back into a draft at once |
| `Close pull request` | Closes it. You can reopen it later |
| `Revert changes` | On a merged pull request, opens a new pull request that reverts it. A toast links to the new one |
| `Delete branch` | After the pull request closes or merges, deletes its head branch from the repository. Local branches and worktrees do not change |

Close, revert, and delete each open a dialog to confirm.

Two notices under the header offer actions on the branch:

| Notice | Actions |
| --- | --- |
| The base branch has commits the pull request lacks, and how many | `Update branch` merges the base into the head branch. `Update with rebase` rebases the head onto it |
| GitHub Actions waits for a maintainer to approve workflows from a fork, and how many runs wait | `Approve` approves them for the current head commit. Select it a second time to confirm |

Update, delete, and approve each send the head commit the tab showed, and the service refuses the action if the branch moved since then.

### Close several pull requests

Hold `Shift` over a list of pull requests, in the `Changes` panel or the search tab, to show each row's actions: `Close`, `Merge`, `Ready for review`, or `Reopen`.

1. Hold `Shift` and drag across open pull requests from one row's `Close` to select several.
2. Release to close them all. `Escape` cancels.

A toast counts the pull requests Caudra closed and lists the reason for each one it could not close.

### Check out a pull request

`Check out` fetches the pull request's head branch into a project whose remote is its repository. The project must be open in the sidebar, on this machine or a [linked node](/docs/serve/nodes/).

| Choice | What it does |
| --- | --- |
| `In a new worktree` | Creates a separate folder and session |
| `In this worktree` | Switches branches unless the worktree has uncommitted changes |

If a linked worktree already has the branch, `In a new worktree` fast-forwards and reuses it. If the main checkout has the branch, Caudra refuses and names that checkout.

A branch from the same repository keeps its name and tracks the remote's branch. Caudra fetches a branch from a fork through the pull request's own ref, into a local branch named `pr/<number>-<slug>`, such as `pr/12-fix-login`.

### Create a pull request

The `Changes` panel shows `Create pull request` when the current branch has no pull request, is not the repository's default branch, and your connection may push to the repository. Caudra creates pull requests only from a branch of the same repository, not from a fork.

The form asks for the base branch, which starts as the default branch, a title, a description, and whether to open the pull request as a draft.

| Commits since the base | Title | Description |
| --- | --- | --- |
| One | From the commit | From the commit |
| Several | From the branch name | Lists the commit subjects |

When the base branch holds pull request templates, the description starts from the first one, and `Template` picks another when there are several. Caudra reads templates from the base branch as committed, never from your working tree:

| Service | Templates |
| --- | --- |
| GitHub | `pull_request_template.md` or `.txt` in `.github/`, the root, or `docs/`, and every `.md` file in a `PULL_REQUEST_TEMPLATE` folder in those places |
| GitLab | Every `.md` file in `.gitlab/merge_request_templates`, with `Default.md` first |

`Generate` writes the title and description with the model of the session open in that worktree, from the commits and the diff between the base and the branch, following the chosen template.

- If you already edited either field, Caudra asks before it replaces them. `Cancel` stops it.
- The request counts toward the session's spend, and the usage ledger records it as `change_request`. See [Token economy](/docs/token-economy/).

When the branch has no upstream or has commits its upstream lacks, the form says so and the button becomes `Push and create`. Caudra pushes the branch to the remote it tracks, or to `origin`, sets it as the upstream, and then creates the pull request. If the push fails, Caudra creates nothing.

The new pull request opens in a tab. If the branch already has an open pull request, the form shows the service's refusal and offers to open it.

### References and mentions

In every comment, reply, review, and description box, typing a sigil suggests what to insert.

| Sigil | Suggests |
| --- | --- |
| `#` | Issues on GitHub and GitLab, and pull requests on GitHub |
| `!` | Merge requests on GitLab |
| `@` | People and teams with access to the repository |

Arrow keys move through the suggestions, `Enter` or `Tab` inserts one, and `Escape` closes them. Suggestions do not open inside code.

In text from the service, Caudra links issue and pull request references such as `#12` and `octo/hello#12`, commit hashes, `@user`, and `@org/team`, as the service itself does. A link to a pull request on a connected host opens it in a tab. Holding `Ctrl` or `Cmd` while selecting the link opens it in a new browser tab instead.

## Search pull requests

The `Pull requests` tab searches every repository of the projects in the sidebar, on this machine and on linked nodes, whose remote is on a connected host. `Repository scope` narrows it to one host or one repository.

Type text to search. Qualifiers narrow the search, and you quote a value that has spaces:

| Qualifier | Values |
| --- | --- |
| `label:` | `label:bug`, `label:bug,docs` for any of several, and `-label:wontfix` to exclude |
| `author:` | `author:<login>` |
| `draft:` | `draft:true`, `draft:false` |
| `review:` | `review:approved`, `review:changes_requested`, `review:required`, `review:none` |
| `checks:` | `checks:success`, `checks:failure`, `checks:pending` |

`Filters` counts active filters. The `Draft`, `Review`, `Checks`, `Author`, and `Labels` controls set the same qualifiers in the search text. `Author` and `Labels` offer values from the loaded results.

| Control | Options |
| --- | --- |
| `State` | `Open`, `Closed`, `Merged`, `All` |
| `Involvement` in `Filters` | `All`, `Reviewing`, `Authored` |
| `Sort` at the foot of `Filters` | `Merge readiness`, `Blocked on me`, `Recently updated`, `Newest`, `Oldest`, `Largest`, `Smallest` |

Results come in three groups: `Authored`, `Review requested`, and `Others`. Each row shows its state, checks, review decision, lines added and removed, author, last update, and labels. `Reset filters` clears filters but keeps the sort.

- The browser remembers involvement, state, and sort.
- When nothing matches, `Clear search` empties the search text and sets involvement, state, and sort back to their defaults.
- A repository that cannot be read shows a notice with its error and `Retry`, and the others still show.
- The refresh button beside `Repository scope` runs the search again.

## Issues

`Find an issue`, in the command palette or the `Changes` panel's `More Actions` menu, opens the issue search. Pick a connection first. The dialog remembers it for the browser tab.

| Search | Result |
| --- | --- |
| Empty | Open issues assigned to you, most recently updated first |
| A key such as `ACME-12`, or a number such as `#12` on GitHub and GitLab | That issue first, then a text search |

GitHub and GitLab issue searches cover the repository of the current worktree. When the worktree has no remote on the connection's host, the dialog says so and does not search.

Select an issue to read its description and comments. To add it as text to an [existing session](/docs/serve/composer/#add-to-a-session), choose `Add to` and the session's title. For a new session, choose `Start a session`, [choose where to work](/docs/serve/chat/), then select `Start session`. The issue appears in the composer for review before you send it.

## Repositories

Git clones and pushes with the credentials of the machine that runs it, such as its SSH keys or credential helper, never with the token of the connection. Git never prompts for a password. If the machine cannot authenticate, the clone or push fails with Git's output.

### Clone a repository

`Clone from a service` appears below the form that adds a project in the sidebar.

1. Pick a connection, search its repositories, and select one.
2. Enter the absolute path of the parent directory. The parent directory must exist. On a linked node, it must lie inside the node's roots.
3. If other machines are linked, pick where to clone in `Machine`.
4. Optionally, change the folder name under `More options`. It defaults to the repository name. The new folder must not exist or must be empty.
5. Select `Clone`.

The clone runs in the background, and the sidebar shows its progress with `Cancel`. Once the clone stops, the row's `⋯` menu has `Retry` and `Dismiss`, and a failed row also shows `Retry`. The finished clone appears as a project.

Caudra clones over SSH first when the machine's other projects use SSH remotes and the service offers an SSH URL. It clones over HTTPS otherwise, or when SSH fails.

### Publish a project

A project with no remote on a connected host shows `Publish to` and the service name, such as `Publish to GitHub`. It is in the sidebar project row's `⋯` menu and right-click menu, and in `More Actions` in the `Changes` panel.

1. Pick the owner, which is your account or one of your organizations or groups.
2. Enter a name and an optional description, and choose whether the repository is private.
3. Select `Publish`. Caudra creates the repository, adds it as the remote `origin`, or as `github` or `gitlab` when `origin` exists, and pushes the current branch with its upstream set.

If the repository was created but the push failed, the form says so, and `Retry push` pushes again without creating another repository.

## Agent access

The [`code`](/docs/code/) tool's `integrations` module lets the agent use the connections saved on the machine its session runs on, whether or not `caudra serve` runs:

| Call | What it does |
|---|---|
| `integrations.list()` | The saved connections, each with its `id`, `service`, `label` such as `alice on github.com`, and the user it signs in as |
| `integrations.request(connection, method, path, { query?, headers?, json?, body?, timeout? })` | Sends one request to the service's REST API and returns `{ status, headers, text, json? }` |
| `integrations.issue(connection, key, { repo? })` | Reads one issue with its body and comments |
| `integrations.search(connection, query, { cursor?, repo? })` | Returns one page of issues, `{ items, next_cursor }`. An empty query lists the open issues assigned to the connection's user |

A call names a connection by its id or its label. Caudra adds the token and hides it as `[secret:connection:<label>]` in every answer and error.

- `request` follows the rules of an app's [connection requests](/docs/apps/#connections): a path under the API root, the same short list of headers, no `sudo` or `_method` query parameter, bodies up to 1 MiB, and a timeout of at most 30 seconds.
- `issue` and `search` take `repo` as an app's calls do.

`list()` never asks. Every other call asks as the `code` tool, scoped to `integration:<service>:<label>`, such as `integration:github:alice on github.com`. A rule matches the scope by prefix, so `integration:github:*` covers every GitHub connection, and `integration:jira:*` every Jira connection:

```toml
[code]
deny = ["integration:jira:*"]
```

| Call | Risk | Plan mode and [read-only agents](/docs/permissions/#read-only-agents) |
| --- | --- | --- |
| `GET`, `HEAD`, `issue()`, `search()` | Low (read) | Allowed |
| `POST`, `PUT`, `PATCH` | Medium (write) | Refused |
| `DELETE` | High (write) | Refused |

- A write prompt shows the method, the path, and the start of what the call sends, or the GraphQL operation it runs.
- A write never runs again when a session resumes.
- When a write times out after Caudra sent it, the error says it may have taken effect. Check the service before the agent tries again.

Answers hold the service's data, such as issue text other people wrote. Caudra treats the `code` tool's result as untrusted and [screens it](/docs/permissions/auto-mode/#content-screening) like any other.

## GitHub

GitHub.com and GitHub Enterprise Server offer every action on this page. For GitHub Enterprise Server, enter its host, such as `github.example.com`. Caudra calls its API at `https://<host>/api/v3` and `https://<host>/api/graphql`, so the machine that runs `caudra serve` must reach that host.

If you [connect through `gh`](#connect-a-service), signing out of `gh` stops the connection.

## GitLab

GitLab works as GitHub does, with these differences:

- `Request changes` needs GitLab 18.9 or later. On an older GitLab, a review offers only `Approve` and `Comment`.
- Reviewers are people. GitLab does not take teams as reviewers.
- `Update with rebase` is the only way to update a branch.
- Auto-merge needs a pipeline on the merge request.
- Caudra keeps viewed marks itself, as [Viewed files](#viewed-files) describes.
- Caudra does not revert merge requests or approve pipelines.
- Caudra cannot delete the source branch of a merge request from a fork.
- Issue searches need a project. A key is `12`, `#12`, or `group/name#12`.

## Gitea, Forgejo, and Codeberg

Gitea, Forgejo, and Codeberg work as GitHub does, with these differences:

| Feature | Gitea | Forgejo | Codeberg |
| --- | --- | --- | --- |
| A line comment covers | One line | A range of lines on Forgejo 16 or later | A range of lines |
| `Reply` on review threads | Gitea 1.27 or later | Forgejo 18 or later | Once Codeberg runs Forgejo 18 |
| `Resolve` on review threads | Gitea 1.26 or later | Forgejo 18 or later | Once Codeberg runs Forgejo 18 |
| `Approve` for workflows | Gitea 28 or later | Not offered | Not offered |

- Older servers still show review threads. Each action appears only when the server supports it.
- Caudra does not revert pull requests on these services.
- A draft is a pull request whose title starts with `WIP:`. `Convert to draft` and `Ready for review` add and remove that prefix.
- Caudra keeps viewed marks itself, as [Viewed files](#viewed-files) describes.
- Reactions show on the description and on the 20 newest comments.
- Codeberg limits how many requests each address sends. When Codeberg refuses a request for its limit, Caudra pauses calls to it and shows the time to try again.
- See [Credentials and network](#credentials-and-network) for attachments on private servers.

## Jira

Jira Cloud connects for issues only, which need no repository. Enter your site, such as `your-team.atlassian.net`, the email of your Atlassian account, and an API token.

- An empty search lists the open issues assigned to you, most recently updated first.
- A search for a key, such as `PROJ-12`, shows that issue first. Other text searches the issues' text.
- Images and other media in Jira issues show as links.

## Credentials and network

For web UI integrations, the `caudra serve` hub contacts the service even when the project or session runs on a [linked node](/docs/serve/nodes/). [Agent access](#agent-access) uses the session machine's own connections.

```mermaid
flowchart LR
  Browser[Browser] -->|requests pages and media| Hub[caudra serve hub]
  Node[Linked node] -->|reports repository remote| Hub
  Hub -->|authenticated requests| Service[GitHub, GitLab, Gitea,<br/>Forgejo, Codeberg, or Jira]
```

Connect services on the hub and make sure it can reach each host. The hub uses the remote reported by the node, without giving the node the token.

- The browser loads images and video in issue and pull request descriptions and comments through `caudra serve`. The server uses the connection's token to fetch media from the code host.
- Images larger than 25 MiB do not appear. Video streams, so you can seek before it finishes loading.
- Media from other sites and all Jira media appear as links. People appear as initials.

Caudra keeps tokens in files that only your user can read, and no API reply contains them.

- Caudra sends a token only to the API of the host it was saved for. A repository remote cannot make Caudra send it anywhere else.
- A browser page can send a token only over HTTPS, from `localhost`, or over Tailscale. Tailscale encrypts the traffic, so a plain HTTP page at the server's tailnet address or MagicDNS name works too.
- Caudra counts a connection as Tailscale when both of its ends have tailnet addresses, which are in `100.64.0.0/10` or `fd7a:115c:a1e0::/48`. Behind a proxy such as `tailscale serve --http`, the server sees the proxy on loopback, so use HTTPS there.

When a service limits requests, Caudra pauses calls to that connection and shows the time to try again. Calls go through the [network proxy](/docs/cli/#network-proxies) that the server's environment names.
