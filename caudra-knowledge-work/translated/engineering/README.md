<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# Engineering Skills

These skills help with standups, code review, architecture decisions, incident response, debugging, and technical documentation. They use your input or data from your source control, project tracker, and monitoring tools.

## Installation

Set `knowledge_work = true` under `[plugins.skill]` in `caudra.toml`.

## Commands

Explicit workflows you invoke with a slash command:

| Command | Description |
|---|---|
| `/knowledge-work:engineering-standup` | Generate a standup update from your recent activity — commits, PRs, tickets, and chat |
| `/knowledge-work:engineering-code-review` | Review code changes — security, performance, style, and correctness |
| `/knowledge-work:engineering-debug` | Structured debugging session — reproduce, isolate, diagnose, and fix |
| `/knowledge-work:engineering-architecture` | Create or evaluate architecture decisions — ADR format with trade-off analysis |
| `/knowledge-work:engineering-incident-response` | Run an incident response workflow — triage, communicate, mitigate, and write postmortem |
| `/knowledge-work:engineering-deploy-checklist` | Pre-deployment checklist — verify tests, review changes, check dependencies, confirm rollback plan |

All commands work with your input (paste code, describe your system, attach files or give their paths) or with data from the checkout and connected tools.

## Skills

The agent loads these skills with the `skill` tool when relevant:

| Skill | Description |
|---|---|
| `knowledge-work/engineering/code-review` | Review code for bugs, security issues, performance, and maintainability |
| `knowledge-work/engineering/incident-response` | Triage and manage production incidents — status updates, runbooks, postmortems |
| `knowledge-work/engineering/system-design` | Design systems and services — architecture diagrams, API design, data modeling |
| `knowledge-work/engineering/tech-debt` | Identify, categorize, and prioritize technical debt — build a remediation plan |
| `knowledge-work/engineering/testing-strategy` | Design test strategies — unit, integration, e2e coverage, test plan creation |
| `knowledge-work/engineering/documentation` | Write and maintain technical documentation — READMEs, API docs, runbooks, onboarding guides |

## Example Workflows

### Morning Standup

```
/knowledge-work:engineering-standup
```

If your tools are connected, I'll pull your recent commits, PR activity, and ticket updates. Otherwise, tell me what you worked on and I'll format it.

### Code Review

```
/knowledge-work:engineering-code-review https://github.com/org/repo/pull/123
```

Share a PR link, paste a diff, or point to files. Get a structured review covering security, performance, correctness, and style.

### Debugging an Issue

```
/knowledge-work:engineering-debug Users are getting 500 errors on the checkout page
```

Walk through a structured debugging process: reproduce, isolate, diagnose, fix. I'll help you think through it systematically.

### Architecture Decision

```
/knowledge-work:engineering-architecture Should we use a message queue or direct API calls between services?
```

Get a structured ADR with options analysis, trade-offs, and a recommendation.

### Incident Response

```
/knowledge-work:engineering-incident-response The payments service is returning 503s
```

Start an incident workflow: triage severity, draft communications, track timeline, and generate a postmortem when resolved.

### Pre-Deploy Check

```
/knowledge-work:engineering-deploy-checklist auth-service v2.3.0
```

Get a customized deployment checklist based on your service and what's changing.

## Standalone + Supercharged

Every command and skill works without any integrations:

| What You Can Do | Standalone | Supercharged With |
|-----------------|------------|-------------------|
| Standup updates | Describe your work | Source control, Project tracker, Chat |
| Code review | Paste diff or code | Source control (pull PRs automatically) |
| Debug sessions | Describe the problem | Monitoring (pull logs and metrics) |
| Architecture decisions | Describe the system | Knowledge base (find prior ADRs) |
| Incident response | Describe the incident | Monitoring, Incident management, Chat |
| Deploy checklists | Describe the deploy | CI/CD, Source control |

## Connected tools

> See [CONNECTORS.md](CONNECTORS.md) for tool categories and `knowledge-work/caudra/tools.md` to check which tools are available.

Use a saved forge or Jira connection for pull requests and tickets, or an MCP server for tools such as monitoring. Specify the repository and project if you work across several.

| Category | Examples | What It Enables |
|---|---|---|
| **Source control** | GitHub, GitLab | PR diffs, commit history, branch status |
| **Project tracker** | Linear, Jira, Asana | Ticket status, sprint data, assignments |
| **Monitoring** | Datadog, New Relic | Logs, metrics, alerts, dashboards |
| **Incident management** | PagerDuty, Opsgenie | On-call schedules, incident tracking, paging |
| **Chat** | Slack, Teams | Team discussions, standup channels |
| **Knowledge base** | Notion, Confluence | ADRs, runbooks, onboarding docs |

See [CONNECTORS.md](CONNECTORS.md) for the full list of supported integrations.

## Settings

To personalize these skills, attach a `settings.local.json` file or give the agent its path:

```json
{
  "name": "Your Name",
  "title": "Software Engineer",
  "team": "Your Team",
  "company": "Your Company",
  "techStack": ["Python", "TypeScript", "PostgreSQL", "AWS"],
  "defaultBranch": "main",
  "deployProcess": "canary"
}
```

If you do not provide a file, the agent will ask for the details it needs.
