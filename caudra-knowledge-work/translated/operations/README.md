<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# Operations Skills

These skills help with vendor management, process documentation, change management, capacity planning, compliance tracking, and resource planning. They use your input or data from your ITSM, project tracker, and other tools.

## Installation

Set `knowledge_work = true` under `[plugins.skill]` in `caudra.toml`.

## Commands

Explicit workflows you invoke with a slash command:

| Command | Description |
|---|---|
| `/knowledge-work:operations-vendor-review` | Evaluate a vendor — cost analysis, risk assessment, contract summary, and renewal recommendation |
| `/knowledge-work:operations-process-doc` | Document a business process — flowcharts, RACI matrices, SOPs, and runbooks |
| `/knowledge-work:operations-change-request` | Create a change management request — impact analysis, rollback plan, approval routing |
| `/knowledge-work:operations-capacity-plan` | Plan resource capacity — workload analysis, headcount modeling, utilization forecasting |
| `/knowledge-work:operations-status-report` | Generate a status report — project updates, KPIs, risks, and action items for leadership |
| `/knowledge-work:operations-runbook` | Create or update an operational runbook — step-by-step procedures for recurring tasks |

All commands work with your input (provide context and details) or with data from connected tools.

## Skills

The agent loads these skills with the `skill` tool when relevant:

| Skill | Description |
|---|---|
| `knowledge-work/operations/vendor-review` | Evaluate, compare, and manage vendor relationships — contracts, performance, risk |
| `knowledge-work/operations/process-optimization` | Analyze and improve business processes — identify bottlenecks, reduce waste, streamline workflows |
| `knowledge-work/operations/change-request` | Plan and execute organizational or technical changes — communication, training, adoption |
| `knowledge-work/operations/risk-assessment` | Identify, assess, and mitigate operational risks — risk registers, impact analysis, controls |
| `knowledge-work/operations/compliance-tracking` | Track compliance requirements — audits, certifications, regulatory deadlines, policy adherence |
| `knowledge-work/operations/capacity-plan` | Plan and optimize resource allocation — capacity, utilization, forecasting, budget |

## Example Workflows

### Evaluating a Vendor

```
/knowledge-work:operations-vendor-review
```

Give the vendor name or contract details, or share a proposal by attachment or path. Get a structured evaluation with cost analysis, risk flags, and a recommendation.

### Documenting a Process

```
/knowledge-work:operations-process-doc employee offboarding
```

Describe the process or walk me through it. Get a complete SOP with flowchart, RACI matrix, and step-by-step procedures.

### Submitting a Change Request

```
/knowledge-work:operations-change-request
```

Describe the change. Get an impact analysis, risk assessment, rollback plan, and communication template ready for approval.

### Planning Capacity

```
/knowledge-work:operations-capacity-plan
```

Attach a team data file, give its path, or describe your resources. Get utilization analysis, bottleneck identification, and headcount recommendations.

### Leadership Status Report

```
/knowledge-work:operations-status-report
```

I'll pull updates from your connected tools (or ask you for input) and generate a polished status report with KPIs, risks, and next steps.

### Creating a Runbook

```
/knowledge-work:operations-runbook monthly close process
```

Walk me through the process once. I'll document it as a repeatable runbook with checklists, troubleshooting, and escalation paths.

## Standalone + Supercharged

Every command and skill works without any integrations:

| What You Can Do | Standalone | Supercharged With |
|-----------------|------------|-------------------|
| Vendor reviews | Provide details, attach proposals or give their paths | Procurement, Knowledge base |
| Process documentation | Describe the process | Knowledge base (existing docs) |
| Change requests | Describe the change | ITSM, Project tracker |
| Capacity planning | Attach a data file or give its path, describe team | Project tracker (workload data) |
| Status reports | Provide updates manually | Project tracker, Chat, Calendar |
| Runbooks | Walk through the process | Knowledge base, ITSM |

## Connected tools

> See [CONNECTORS.md](CONNECTORS.md) for tool categories and `knowledge-work/caudra/tools.md` to check which tools are available.

Connect your tools for a richer experience:

| Category | Examples | What It Enables |
|---|---|---|
| **ITSM** | ServiceNow, Zendesk | Ticket management, change requests, incident tracking |
| **Project tracker** | Asana, Jira, monday.com | Project status, resource allocation, task tracking |
| **Knowledge base** | Notion, Confluence | Process docs, runbooks, policies |
| **Chat** | Slack, Teams | Team coordination, approvals, status updates |
| **Calendar** | Google Calendar, Microsoft 365 | Meeting scheduling, deadline tracking |
| **Email** | Gmail, Microsoft 365 | Vendor communications, approvals |

See [CONNECTORS.md](CONNECTORS.md) for the full list of tool categories.

## Settings

To personalize these skills, ask the agent to save these details with the `memory` tool, such as in an `operations-profile.md` note, or keep them in a `settings.local.json` file and give the agent its path:

```json
{
  "company": "Your Company",
  "team": "Operations",
  "reportingCadence": "weekly",
  "approvalChain": ["Manager", "Director", "VP"],
  "complianceFrameworks": ["SOC 2", "ISO 27001"],
  "fiscalYearStart": "January"
}
```

If you do not provide a file, the agent will ask for the details it needs.
