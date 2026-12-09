---
title: "Integrations"
description: "Review pull requests on GitHub, GitLab, Gitea, Forgejo, and Codeberg, and find their issues and Jira issues in the Caudra web UI (experimental)."
---

Integrations connect the [web UI](/docs/serve/#web-ui) to services outside Caudra. With GitHub, GitLab, Gitea, Forgejo, and Codeberg you review and merge pull requests and merge requests in a tab, check them out, and clone and publish repositories. With every service you find issues and hand them to a session.

Integrations are part of the [web server](/docs/serve/), which is experimental. The agent can call a service through one of your connections with the `code` tool's [`integrations` module](#agent-access), and an [app](/docs/apps/#connections) can too. Neither sees the connection's token.

| Service | What you can do |
| --- | --- |
| GitHub and GitHub Enterprise Server | Pull requests: create, read, review, comment, react, edit, merge, auto-merge, revert, close, reopen, mark ready or draft, check out. Issues: find and read. Repositories: clone and publish. |
| GitLab.com and self-managed GitLab | Merge requests: the same as pull requests, except revert and workflow approval. Issues: find and read. Repositories: clone and publish. See [GitLab](#gitlab). |
| Gitea, Forgejo, and Codeberg | Pull requests: the same as on GitHub, except revert. Issues: find and read. Repositories: clone and publish. See [Gitea, Forgejo, and Codeberg](#gitea-forgejo-and-codeberg). |
| Jira Cloud | Issues: find and read. |

This page says pull request throughout. On GitLab, the same controls name merge requests, and numbers start with `!`, such as `!7`.

## Connect a service

Open **Settings** > **Integrations**, or run **Integrations** from the command palette, to open the `/hub/integrations` [page](/docs/serve/#server-pages). Each service has a card that lists its connections. **Add connection** on the card opens the form.

- **GitHub.** Enter the host, which is `github.com` or your GitHub Enterprise Server host. Then pick one way to sign in:
  - **Token.** Paste a personal access token. **Create a token** opens GitHub's token page. The token needs read access to the repositories you open, and write access to pull requests and issues for reviews and merges. Other actions need the matching permission on GitHub, and Caudra hides or disables an action your account cannot take.
  - **Use this machine's gh login.** Caudra runs `gh auth token --hostname <host>` on the machine that runs the server each time it needs a token, and saves nothing. Sign in with `gh auth login` first.
- **GitLab.** Enter the host, which is `gitlab.com` or your self-managed GitLab host. Then pick one way to sign in:
  - **Token.** Paste a personal access token with the `api` scope. A token with only `read_api` reads merge requests and issues but cannot change them. **Create a token** opens GitLab's token page with the name `Caudra` and the `api` scope filled in.
  - **Use this machine's glab login.** Caudra runs `glab config get token --host <host>` on the machine that runs the server each time it needs a token, and saves nothing. When glab signed in through OAuth, Caudra first runs `glab auth status`, which renews an expired token. Sign in with `glab auth login --hostname <host>` first.
- **Gitea and Forgejo.** Enter the host of your server, such as `git.example.com`, and paste an access token. **Create a token** opens the server's token page. The token needs read and write access to repositories and issues, read access to your user, and read access to organizations.
- **Codeberg.** Paste an access token made the same way. Codeberg always connects to `codeberg.org`, so the form asks for no host.
- **Jira.** Enter your site, such as `your-team.atlassian.net`, the email of your Atlassian account, and an API token. **Create a token** opens Atlassian's API token page.

Caudra checks the credentials before it saves the connection. For Gitea and Forgejo it also checks which product the server runs, and refuses a Forgejo server connected as Gitea, or the reverse. A host has one connection, so connecting it again with the same service replaces it. To connect a host as another service, disconnect it first. Opening the integrations page checks every connection again, and each shows **Checking…** until it answers. In a connection's **⋯** menu, **Recheck** tests it, and **Disconnect** deletes it and its credentials. When a check fails, the connection says why and offers **Recheck** beside the reason.

## Pull requests

Pull requests appear in the **Changes** panel when the current worktree has a remote on a connected host that has pull requests. Caudra reads the host and repository from the fetch URL of the branch's upstream remote, or from `origin`.

- The current branch's pull request shows at the top with its state, checks, and review decision.
- **Pull requests** lists the repository's pull requests, filtered by open, closed, or all. **All pull requests** opens the [search tab](#search-pull-requests).
- **Pull requests** in the command palette opens the search tab too.

A pull request opens in a [center tab](/docs/serve/#center-tabs) named after its number and title. The tab refreshes when the window gets focus and every minute while you can see it. The header shows the author, the base and head branches, **Open on the web**, **Add to** a session, **Check out**, and the reviewers and labels.

- **Conversation** shows the description, comments, and reviews in order. You can add a comment.
- **Checks** lists check runs and commit statuses with their results and links.
- **Files** lists the changed files. A file shows its diff when you expand it. Each review thread appears in the diff below the line it comments on, and a collapsed region around that line opens. Outdated threads, and threads on lines the diff does not show, appear under the diff and start collapsed. You can reply to a thread, resolve it, or reopen it. A binary file shows the same view as a binary diff in [Files and Changes](/docs/serve/#files-and-changes-experimental), with its bytes fetched through `caudra serve`. PDFs from a pull request show no preview.

To review, point at a line in the diff and select **+** in its gutter, or move focus to it with Tab. Shift+select **+** on a second line of the same side to comment on the lines between them. The comment box opens below the line. Add your line comments, then submit them as one review with **Approve**, **Request changes**, or **Comment**. GitHub accepts only **Comment** on your own pull request. The tab keeps unsent line comments in memory and shows them in the diff until you submit or discard them.

**Add to** and a session's title puts a pull request, a review thread, or a failed check into that session's message box as text. Its chevron picks another session, as [Add to a session](/docs/serve/#add-to-a-session) describes, and Caudra remembers the choice for each pull request, thread, and check.

### Edit, comment, and react

If you may change the pull request, a pencil beside the title edits it. Enter saves and Escape cancels. **Edit description** opens the description with **Write** and **Preview** tabs. Ctrl+Enter, or Cmd+Enter on macOS, saves it. Selecting a task-list checkbox in the description ticks or clears it and saves the description at once.

Your own comments have **Edit comment** and **Delete**. Delete asks you to confirm.

The description, each comment, and each review show their reactions. Select a reaction to add or remove yours, or **Add a reaction** to pick one of the eight that GitHub and GitLab share.

### Reviewers and labels

**Reviewers** and **Labels** under the header list the pull request's reviewers and labels, and you can change them there. **Change reviewers** searches the people and teams with access to the repository. Select one to request a review, and select a requested one again to remove the request. Each reviewer's ring shows whether they approved, requested changes, commented, or have yet to review. Requesting reviews needs write access to the repository.

**Change labels** lists the repository's labels. Select a label to add or remove it. Changing labels needs triage access. When the repository has more labels than the list holds, apply the rest on the service.

### Viewed files

Each file in **Files** has a **Viewed** checkbox, and the top of the list counts the files you viewed. Marking a file collapses it. Shift+select a checkbox to mark every file between it and the one you marked last. A file that changed after you marked it shows **Changed**.

On GitHub, the marks are GitHub's own, so they match what GitHub shows. GitLab, Gitea, Forgejo, and Codeberg keep no marks that Caudra can reach, so Caudra keeps them in its state directory for each connection. The service does not show them, and **Disconnect** deletes them.

### Merge

**Merge method** offers the methods the repository allows, and Caudra remembers the last one you used in each repository. **Merge pull request** opens a dialog where you edit the commit title and message, unless the method is rebase. **Merge** in the dialog merges the pull request. Caudra sends the head commit the tab showed, so the service refuses the merge if someone pushed since then. The tab then shows the refusal and loads the pull request again.

The arrow beside the merge button offers **Merge now**, **Enable auto-merge**, and **Disable auto-merge**. Auto-merge merges with the chosen method once the required checks and reviews pass. When the repository merges through a merge queue, Caudra adds the pull request to the queue through auto-merge.

A closed pull request shows **Reopen pull request** in place of the merge button, and a draft shows **Ready for review**. Both follow your permissions on the repository, as the actions in **More actions** do.

### More actions

**More actions** (⋯) at the end of the merge row holds the rarer actions:

- **Convert to draft** turns an open pull request back into a draft at once.
- **Close pull request** closes it. You can reopen it later.
- **Revert changes**, on a merged pull request, opens a new pull request that reverts it. A toast links to the new one.
- **Delete branch**, after the pull request closes or merges, deletes its head branch from the repository. Local branches and worktrees do not change.

Close, revert, and delete each open a dialog to confirm.

Two notices under the header offer actions on the branch:

- When the base branch has commits the pull request lacks, a notice says how many. **Update branch** merges the base into the head branch, and **Update with rebase** rebases the head onto it.
- GitHub Actions does not run workflows from a fork until a maintainer approves them. A notice counts the runs that wait, and **Approve** approves them for the current head commit. Select it a second time to confirm.

Update, delete, and approve each send the head commit the tab showed, and the service refuses the action if the branch moved since then.

### Close several pull requests

Hold Shift over a list of pull requests, in the Changes panel or the search tab, to show each row's actions: **Close**, **Merge**, **Ready for review**, or **Reopen**. Hold Shift and drag across open pull requests from one row's **Close** to select several, then release to close them all. Escape cancels. A toast counts the pull requests Caudra closed and lists the reason for each one it could not close.

### Check out a pull request

**Check out** fetches the pull request's head branch into a project whose remote is its repository. The project must be open in the sidebar, on this machine or a [linked node](/docs/serve/#linked-processes-experimental).

- **In a new worktree** creates a worktree with its own folder and session. If a linked worktree already has the branch, Caudra fast-forwards that worktree and uses it. If the main checkout has the branch, Caudra refuses and names it.
- **In this worktree** switches the current worktree to the branch. Caudra refuses when the worktree has uncommitted changes.

A branch from the same repository keeps its name and tracks the remote's branch. Caudra fetches a branch from a fork through the pull request's own ref, into a local branch named `pr/<number>-<slug>`, such as `pr/12-fix-login`.

### Create a pull request

When the current branch has no pull request, is not the repository's default branch, and your connection may push to the repository, the Changes panel shows **Create pull request**. The form asks for the base branch, which starts as the default branch, a title, a description, and whether to open it as a draft. With one commit since the base, the title and description come from that commit. With several, the title comes from the branch name and the description lists the commit subjects.

When the base branch holds pull request templates, the description starts from the first one, and **Template** picks another when there are several. Caudra reads templates from the base branch as committed, never from your working tree:

- GitHub: `pull_request_template.md` or `.txt` in `.github/`, the root, or `docs/`, and every `.md` file in a `PULL_REQUEST_TEMPLATE` folder in those places.
- GitLab: every `.md` file in `.gitlab/merge_request_templates`, with `Default.md` first.

**Generate** writes the title and description with the model of the session open in that worktree, from the commits and the diff between the base and the branch, following the chosen template. If you already edited either field, Caudra asks before it replaces them. **Cancel** stops it. The request counts toward the session's spend, and the usage ledger records it as `change_request`. See [Token economy](/docs/token-economy/).

When the branch has no upstream or has commits its upstream lacks, the form says so and the button becomes **Push and create**. Caudra pushes the branch to the remote it tracks, or to `origin`, sets it as the upstream, and then creates the pull request. If the push fails, Caudra creates nothing. The new pull request opens in a tab. If the branch already has an open pull request, the form shows the service's refusal and offers to open it.

Caudra creates pull requests only from a branch of the same repository, not from a fork.

### References and mentions

In every comment, reply, review, and description box, typing a sigil suggests what to insert:

- `#` suggests issues on GitHub and GitLab, and pull requests on GitHub.
- `!` suggests merge requests on GitLab.
- `@` suggests people and teams with access to the repository.

Arrow keys move through the suggestions, Enter or Tab inserts one, and Escape closes them. Suggestions do not open inside code.

In text from the service, Caudra links issue and pull request references such as `#12` and `octo/hello#12`, commit hashes, `@user`, and `@org/team`, as the service itself does. A link to a pull request on a connected host opens it in a tab. Ctrl+select or Cmd+select opens it in a new browser tab instead.

## Search pull requests

The **Pull requests** tab searches every repository of the projects in the sidebar, on this machine and on linked nodes, whose remote is on a connected host. **Repository scope** narrows it to one host or one repository.

- Type text to search. Qualifiers narrow the search: `label:bug`, `label:bug,docs` for any of several, `-label:wontfix`, `author:<login>`, `draft:true` or `draft:false`, `review:approved`, `review:changes_requested`, `review:required`, or `review:none`, and `checks:success`, `checks:failure`, or `checks:pending`. Quote a value that has spaces.
- **State** picks **Open**, **Closed**, **Merged**, or **All**.
- **Filters** holds the rest, and counts the ones that are on. **Involvement** picks **All**, **Reviewing**, or **Authored**. **Draft**, **Review**, **Checks**, **Author**, and **Labels** set the same qualifiers in the search text. **Author** and **Labels** offer the values in the loaded results. **Reset filters** clears them and keeps the sort.
- **Sort**, at the foot of **Filters**, orders by **Merge readiness**, **Blocked on me**, **Recently updated**, **Newest**, **Oldest**, **Largest**, or **Smallest**.

Results come in three groups: **Authored**, **Review requested**, and **Others**. Each row shows its state, checks, review decision, lines added and removed, author, last update, and labels. The browser remembers involvement, state, and sort. When nothing matches, **Clear search** empties the search text and sets involvement, state, and sort back to their defaults. A repository that cannot be read shows a notice with its error and **Retry**, and the others still show. The refresh button beside **Repository scope** runs the search again.

## Issues

**Find an issue**, in the command palette or the Changes panel's **More Actions** menu, opens the issue search. Pick a connection first. The dialog remembers it for the browser tab.

- With an empty search, the dialog lists open issues assigned to you, most recently updated first.
- A search for a key such as `ACME-12`, or a number such as `#12` on GitHub and GitLab, opens that issue first. A text search follows it.
- GitHub and GitLab issue searches cover the repository of the current worktree. When the worktree has no remote on the connection's host, the dialog says so and does not search.

Select an issue to read its description and comments. **Add to** and a session's title adds the issue as text to that [session](/docs/serve/#add-to-a-session). **Start a session** starts a new session and attaches the issue to its composer.

## Repositories

Git clones and pushes with the credentials of the machine that runs it, such as its SSH keys or credential helper, never with the token of the connection. Git never prompts for a password. If the machine cannot authenticate, the clone or push fails with Git's output.

### Clone a repository

**Clone from a service** appears below the form that adds a project in the sidebar. Pick a connection, search its repositories, and select one. Enter the absolute path of the parent directory. **Machine** picks where to clone and shows only when other machines are linked. **More options** holds the folder name, which defaults to the repository name. **Clone** runs in the background. The sidebar shows its progress with **Cancel** while it runs. Once the clone stops, the row's **⋯** menu has **Retry** and **Dismiss**, and a failed row also shows **Retry**. The finished clone appears as a project.

The parent directory must exist, and the new folder must not exist or must be empty. On a linked node, the parent must lie inside the node's roots. Caudra clones over SSH first when the machine's other projects use SSH remotes and the service offers an SSH URL, and over HTTPS otherwise or when SSH fails.

### Publish a project

A project with no remote on a connected host shows **Publish to** and the service name, such as **Publish to GitHub**. In the sidebar it is in the project row's **⋯** menu and its right-click menu, and in the Changes panel it is in **More Actions**. Pick the owner, which is your account or one of your organizations or groups, a name, an optional description, and whether it is private. **Publish** creates the repository, adds it as the remote `origin`, or as `github` or `gitlab` when `origin` exists, and pushes the current branch with its upstream set.

If the repository was created but the push failed, the form says so and **Retry push** pushes again without creating another repository.

## Agent access

The [`code`](/docs/code/) tool's `integrations` module lets the agent use the connections saved on the machine its session runs on, whether or not `caudra serve` runs:

| Call | What it does |
|---|---|
| `integrations.list()` | The saved connections, each with its `id`, `service`, `label` such as `alice on github.com`, and the user it signs in as |
| `integrations.request(connection, method, path, { query?, headers?, json?, body?, timeout? })` | Sends one request to the service's REST API and returns `{ status, headers, text, json? }` |
| `integrations.issue(connection, key, { repo? })` | Reads one issue with its body and comments |
| `integrations.search(connection, query, { cursor?, repo? })` | Returns one page of issues, `{ items, next_cursor }`. An empty query lists the open issues assigned to the connection's user |

A call names a connection by its id or its label. `request` follows the rules of an app's [connection requests](/docs/apps/#connections): a path under the API root, the same short list of headers, no `sudo` or `_method` query parameter, bodies up to 1 MiB, and a timeout of at most 30 seconds. `issue` and `search` take `repo` as an app's calls do. Caudra adds the token and hides it as `[secret:connection:<label>]` in every answer and error.

`list()` never asks. Every other call asks as the `code` tool, scoped to `integration:<service>:<label>`, such as `integration:github:alice on github.com`. A rule matches the scope by prefix, so `integration:github:*` covers every GitHub connection, and `integration:jira:*` every Jira connection:

```toml
[code]
deny = ["integration:jira:*"]
```

GET and HEAD requests, `issue()`, and `search()` are reads at low risk, and plan mode and [read-only agents](/docs/permissions/#read-only-agents) allow them. Every other method changes the service. POST, PUT, and PATCH are medium risk, DELETE is high risk, and plan mode refuses all four. A write prompt shows the method, the path, and the start of what the call sends, or the GraphQL operation it runs. A write never runs again when a session resumes. When a write times out after Caudra sent it, the error says it may have taken effect, so check the service before the agent tries again.

Answers hold the service's data, such as issue text other people wrote. Caudra treats the `code` tool's result as untrusted and [screens it](/docs/permissions/#decision-engine-advice) like any other.

## GitHub

GitHub.com and GitHub Enterprise Server offer every action on this page. For GitHub Enterprise Server, enter its host, such as `github.example.com`. Caudra calls its API at `https://<host>/api/v3` and `https://<host>/api/graphql`, so the machine that runs `caudra serve` must reach that host.

With **Use this machine's gh login**, run `gh auth login --hostname <host>` on that machine first. Caudra asks `gh` for the token on every call, so signing out of `gh` also stops the connection.

## GitLab

GitLab works as GitHub does, with these differences:

- **Request changes** needs GitLab 18.9 or later. On an older GitLab, a review offers only **Approve** and **Comment**.
- Reviewers are people. GitLab does not take teams as reviewers.
- **Update with rebase** is the only way to update a branch.
- Auto-merge needs a pipeline on the merge request.
- Caudra keeps viewed marks itself, as [Viewed files](#viewed-files) describes.
- Caudra does not revert merge requests or approve pipelines.
- Caudra cannot delete the source branch of a merge request from a fork.
- Issue searches need a project. A key is `12`, `#12`, or `group/name#12`.

## Gitea, Forgejo, and Codeberg

Gitea, Forgejo, and Codeberg work as GitHub does, with these differences:

- A line comment covers one line on Gitea. On Forgejo 16 or later and on Codeberg it can cover a range of lines.
- Replying to a review thread and resolving it need Gitea 1.27 or Forgejo 18. On older servers, and on Codeberg until it runs Forgejo 18, threads show without **Reply** and **Resolve**.
- **Approve workflows to run** needs Gitea 28 or later. Forgejo and Codeberg do not offer it.
- Caudra does not revert pull requests on these services.
- A draft is a pull request whose title starts with `WIP:`. **Mark as draft** and **Ready for review** add and remove that prefix.
- Caudra keeps viewed marks itself, as [Viewed files](#viewed-files) describes.
- Reactions show on the description and on the 20 newest comments.
- Codeberg limits how many requests each address sends. Caudra sends fewer requests to Codeberg at once and reuses answers for longer. When Codeberg refuses a request for its limit, Caudra pauses calls to it and shows the time to try again.
- Images and video attached to issues and pull requests show in the page. On a server that needs a sign-in, Caudra fetches them with your token.

## Jira

Jira Cloud connects for issues only, which need no repository. Enter your site, such as `your-team.atlassian.net`, the email of your Atlassian account, and an API token.

- An empty search lists the open issues assigned to you, most recently updated first.
- A search for a key, such as `PROJ-12`, shows that issue first. Other text searches the issues' text.
- Images and other media in Jira issues show as links.

## Credentials and network

The machine that runs `caudra serve` makes every call to the services. The browser talks only to Caudra, and the page cannot load images from other sites. People show as initials.

Images and video that GitHub, GitLab, Gitea, Forgejo, or Codeberg hosts, in pull request and issue descriptions and comments, show in the page. The browser never fetches them from the service. It asks `caudra serve` for a ticket for each URL, and loads the file from the server under that ticket. A ticket opens one URL for one hour, holds no token, and stops working when the device that asked for it signs out. The server fetches the file with the connection's token, which stays on the server. An image larger than 25 MiB does not show. Video streams, so you can seek in it before it finishes loading. Images from any other site, and all media in Jira, show as links.

Caudra keeps connections in its state directory. Tokens are in files that only your user can read, and no API reply contains them. Caudra sends a token only to the API of the host it was saved for. A repository remote cannot make Caudra send it anywhere else. A browser page can send a token only over HTTPS, from `localhost`, or over Tailscale. Tailscale encrypts the traffic, so a plain HTTP page at the server's tailnet address or MagicDNS name works too. Caudra counts a connection as Tailscale when both of its ends have tailnet addresses, which are in `100.64.0.0/10` or `fd7a:115c:a1e0::/48`. Behind a proxy such as `tailscale serve --http`, the server sees the proxy on loopback, so use HTTPS there.

When a session or project lives on a [linked node](/docs/serve/#linked-processes-experimental), the node reports the repository remote and the hub makes the calls. Connect services on the hub, and make sure the hub can reach your GitHub Enterprise Server, GitLab, Gitea, Forgejo, or Jira site.

When a service limits requests, Caudra pauses calls to that connection and shows the time to try again. Calls go through the [network proxy](/docs/cli/#network-proxies) that the server's environment names.
