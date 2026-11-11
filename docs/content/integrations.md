---
title: "Integrations"
description: "Review GitHub pull requests and find GitHub and Jira issues in the Caudra web UI (experimental)."
---

Integrations connect the [web UI](/docs/serve/#web-ui) to services outside Caudra. With GitHub you review and merge pull requests in a tab. With GitHub and Jira you find issues and hand them to a session.

Integrations are part of the [web server](/docs/serve/), which is experimental. The agent does not use them. It keeps using `gh`, its shell, and your [MCP servers](/docs/mcp/).

| Service | What you can do |
| --- | --- |
| GitHub and GitHub Enterprise Server | Pull requests: read, review, comment, merge, close, reopen, mark ready or draft. Issues: find and read. |
| Jira Cloud | Issues: find and read. |

## Connect a service

Open **Settings** > **Integrations**, or run **Integrations** from the command palette. Each service lists its connections and a form to add one.

- **GitHub.** Enter the host, which is `github.com` or your GitHub Enterprise Server host. Then pick one way to sign in:
  - **Token.** Paste a personal access token. **Create a token** opens GitHub's token page. The token needs read access to the repositories you open, and write access to pull requests and issues for reviews and merges.
  - **Use this machine's gh login.** Caudra runs `gh auth token --hostname <host>` on the machine that runs the server each time it needs a token, and saves nothing. Sign in with `gh auth login` first.
- **Jira.** Enter your site, such as `your-team.atlassian.net`, the email of your Atlassian account, and an API token. **Create a token** opens Atlassian's API token page.

Caudra checks the credentials before it saves the connection. A host has one connection per service, so connecting again replaces it. **Recheck** tests a saved connection, and **Disconnect** deletes it and its credentials.

## Pull requests

Pull requests appear in the **Changes** panel when the current worktree has a remote on a connected GitHub host. Caudra reads the host and repository from the fetch URL of the branch's upstream remote, or from `origin`.

- The current branch's pull request shows at the top with its state, checks, and review decision.
- **Pull requests** lists the repository's pull requests, filtered by open, closed, or all.
- **Open pull requests** in the command palette lists them in a dialog.

A pull request opens in a [center tab](/docs/serve/#center-tabs) named after its number and title. The tab refreshes when the window gets focus and every minute while you can see it.

- **Conversation** shows the description, comments, and reviews in order. You can add a comment.
- **Checks** lists check runs and commit statuses with their results and links.
- **Files** lists the changed files. A file shows its diff when you expand it. Review threads appear under the diff with their line and side. You can reply to a thread, resolve it, or reopen it. Outdated threads start collapsed.

To review, add line comments with a line number and a side, then submit them as one review with **Approve**, **Request changes**, or **Comment**. The tab keeps unsent line comments in memory until you submit or discard them.

**Merge** offers the methods the repository allows and lets you edit the commit title and message. Caudra sends the head commit the tab showed, so GitHub refuses the merge if someone pushed since then. The tab then shows the refusal and loads the pull request again. **Close**, **Reopen**, **Ready for review**, and **Convert to draft** follow your permissions on the repository.

**Add to chat** puts a pull request, a review thread, or a failed check into the composer as text.

## Issues

**Find an issue** in the command palette, or **Issues** in the Changes panel, opens the issue search. Pick a connection first. The dialog remembers it for the browser tab.

- With an empty search, the dialog lists open issues assigned to you, most recently updated first.
- A search for a key such as `ACME-12`, or a number such as `#12` on GitHub, opens that issue first. A text search follows it.
- GitHub issue searches cover the repository of the current worktree. When the worktree has no remote on the connection's host, the dialog says so and does not search.

Select an issue to read its description and comments. **Add to chat** adds the issue as text to the open session's composer. **Start a session** starts a new session and attaches the issue to its composer.

## Credentials and network

The machine that runs `caudra serve` makes every call to GitHub and Jira. The browser talks only to Caudra, and the page cannot load images from other sites. Images in descriptions and comments show as links, and people show as initials.

Caudra keeps connections in its state directory. Tokens are in files that only your user can read, and no API reply contains them. Caudra sends a token only to the API of the host it was saved for. A repository remote cannot make Caudra send it anywhere else. A browser page that is not on HTTPS or `localhost` cannot send a token.

When a session or project lives on a [linked node](/docs/serve/#linked-processes-experimental), the node reports the repository remote and the hub makes the calls. Connect services on the hub, and make sure the hub can reach your GitHub Enterprise Server or Jira site.

When a service limits requests, Caudra pauses calls to that connection and shows the time to try again. Calls go through the [network proxy](/docs/cli/#network-proxies) that the server's environment names.
