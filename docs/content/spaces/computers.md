---
title: "Computers and browser"
description: "Which computers and browser profiles the agents of a space see, and how its limits hold there."
---

The agents of a [space](/docs/spaces/) see only the [computers](/docs/computers/) and [browser profiles](/docs/serve/browser/#browser-profiles) that belong to it or that you share with it. You see all of them.

## Computers of a space

A computer belongs to one space, together with its terminals. Screenshots and files that an agent saved from it stay with the space of that agent, also after you move the computer or stop sharing it.

- A computer that an agent creates belongs to the space of that agent.
- A new computer belongs to the open space in the web UI or to `General` from the command line. `caudra space move computer devbox Acme` moves it to `Acme`.
- A clone belongs to the space of the original by default. Caudra shares it with nobody.
- A computer that [moves to another machine](/docs/computers/#move-and-copy-computers) keeps its space and the spaces it is shared with. A copy on another machine belongs to the space of the original, and is shared with nobody.
- Once you use spaces, limits or pauses, agents on the hub can use the computers of a linked machine only if the machine [applies the hub's spaces](/docs/spaces/#spaces-on-linked-machines). You can always use them.

Agents of a space you share a computer with can use it like one of their own. They can also remove it or move it to another machine. If you share it for reading, they can see its screen and read its files and terminals. They cannot run commands in it or change it.

Every space can start computers from your [templates](/docs/computers/#publish-a-template). As soon as you have a second space, agents can no longer update a template or copy its draft as a new template.

## Websites a computer can reach

If a space [limits websites](/docs/spaces/limits/#limit-websites), a computer that one of its agents creates from an image gets the list as its [firewall](/docs/computers/#change-a-firewall). A linked or disposable computer that an agent creates starts offline.

- With a list of allowed websites, the computer reaches only those hosts and their subdomains, on ports 80 and 443. The list can hold up to 64 hosts, but no top-level domain such as `org`.
- With a list of blocked websites, the computer reaches the rest of the internet. The list can hold up to 256 hosts, and neither a top-level domain such as `com` nor a public IP address.

If a firewall cannot hold the list, the agent can only create computers without a network.

Computers you create yourself and computers that exist already keep the firewall they have. Change it after you move such a computer to the space or change the list:

- On the **Computers** page you set the websites a computer may reach. The page also lists the websites its firewall blocks, but you cannot change them there. If you choose a firewall profile, the blocked websites are dropped, unless the profile blocks them too. The page shows this before you save.
- A policy you set with [`caudra computer firewall`](/docs/cli/subcommands/#computer-firewalls) replaces the whole list. To keep websites blocked, name them under `denied_hosts` in the JSON policy.

## Sessions in a computer of a space

A [session in a computer](/docs/computers/sessions/) follows the limits and the budget of the space its computer belongs to.

- The agent's shell and file tools in the computer count as `computer:exec`. When its space blocks the `shell` tool or [allows only commands that read](/docs/spaces/limits/#allow-only-commands-that-read), an agent can still run commands in a computer, except those under [`blocked`](/docs/spaces/limits/#block-single-commands-and-files). Block `computer` to prevent that.
- A turn that runs in a computer stops when you pause the space, block `computer`, or change the limits on MCP servers, MCP tools or single calls (`blocked`).
- A turn also stops before its next model request when the space blocks the model or has spent its budget. The session says which space stopped it.
- A stopped turn does not go on by itself when you resume the space or raise the budget. Send a prompt to continue.
- If Caudra in the computer is too old to hold the limits, the session asks you to [update it](/docs/computers/sessions/#update-caudra-in-a-computer) first.

## Browser profiles of a space

The profile of a project belongs to the space of the project. If you share a project that uses no named profile, agents of the other space use the same cookies and logins. If you share it for reading, they can read open pages but cannot open or click anything.

A new [named profile](/docs/serve/browser/#browser-profiles) belongs to the open space in the web UI or to `General` from the command line. Under `All spaces`, choose `Space` in the form. To move a profile, run `caudra space move browser_profile work Acme`.

Agents of other spaces do not see the profile unless you share it. If their project uses it, they work in the project's own profile instead, without its logins.

If a space limits websites, the tabs its agents open load nothing from other websites. Pages in those tabs also cannot use what Caudra cannot check:

- WebSocket, WebTransport and WebRTC connections. A page that updates live, such as a chat, may stop updating.
- Shared workers, service workers and requests sent with `fetchLater`.
- A passkey or FedCM, the browser's own sign-in through another website, while an agent uses the page.

Tabs you open yourself are not limited until an agent uses them, and neither is a tab of an agent while you control it. After you take over a tab, reload the page, because an open page keeps these restrictions until it loads again.

The agents of such a space cannot use the headless shell, because it loads pages ahead of a visit and Caudra cannot check them. Use the full Chrome for Testing, or set [`[browser] executable`](/docs/serve/browser/#find-or-download-a-browser) to your own Chrome or Chromium.
