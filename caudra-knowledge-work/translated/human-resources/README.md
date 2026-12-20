<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# HR Skills

These skills help with recruiting, onboarding, performance management, policy guidance, and compensation analysis. They use your input or data from your HRIS, ATS, and other tools.

## Installation

Set `knowledge_work = true` under `[plugins.skill]` in `caudra.toml`.

## Commands

Explicit workflows you invoke with a slash command:

| Command | Description |
|---|---|
| `/knowledge-work:human-resources-draft-offer` | Draft an offer letter with compensation details, start date, and terms |
| `/knowledge-work:human-resources-onboarding` | Generate an onboarding checklist and first-week plan for a new hire |
| `/knowledge-work:human-resources-performance-review` | Structure a performance review — self-assessment prompts, manager template, calibration prep |
| `/knowledge-work:human-resources-policy-lookup` | Find and explain company policies — PTO, benefits, expense, travel, remote work |
| `/knowledge-work:human-resources-comp-analysis` | Analyze compensation data — benchmarking, band placement, equity refresh modeling |
| `/knowledge-work:human-resources-people-report` | Generate headcount, attrition, diversity, or org health reports |

All commands work with your input (provide context and details) or with data from connected tools.

## Skills

The agent loads these skills with the `skill` tool when relevant:

| Skill | Description |
|---|---|
| `knowledge-work/human-resources/recruiting-pipeline` | Track and manage recruiting pipeline — source, screen, interview, offer stages |
| `knowledge-work/human-resources/policy-lookup` | Answer questions about company policies, benefits, and procedures |
| `knowledge-work/human-resources/comp-analysis` | Benchmark compensation against market data — base, equity, total comp |
| `knowledge-work/human-resources/org-planning` | Headcount planning, org design, and team structure optimization |
| `knowledge-work/human-resources/people-report` | Analyze workforce data — attrition trends, engagement signals, diversity metrics |
| `knowledge-work/human-resources/interview-prep` | Create structured interview plans — competency-based questions, scorecards, debrief templates |

## Example Workflows

### Drafting an Offer

```
/knowledge-work:human-resources-draft-offer
```

Tell me the role, level, location, and comp details. Get a complete offer letter draft with terms, equity breakdown, and benefits summary.

### Onboarding a New Hire

```
/knowledge-work:human-resources-onboarding
```

Provide the new hire's name, role, team, and start date. Get a comprehensive onboarding checklist, first-week calendar, tool access list, and buddy assignment template.

### Preparing for Performance Reviews

```
/knowledge-work:human-resources-performance-review
```

Get templates for self-assessments, manager reviews, and calibration. I'll help structure feedback that's specific, actionable, and fair.

### Understanding Benefits

Just ask naturally:
```
What's our parental leave policy?
```

The agent loads `knowledge-work/human-resources/policy-lookup` with the `skill` tool and searches your connected knowledge base for the answer.

### Compensation Benchmarking

```
/knowledge-work:human-resources-comp-analysis
```

Provide a compensation file or describe your bands. Get market comparisons, band placement analysis, and recommendations for adjustments.

## Standalone + Supercharged

Every command and skill works without any integrations:

| What You Can Do | Standalone | Supercharged With |
|-----------------|------------|-------------------|
| Draft offers | Provide details manually | HRIS, ATS for auto-fill |
| Onboarding checklists | Describe your process | HRIS, Knowledge base for templates |
| Performance reviews | Manual input | HRIS for review history |
| Policy lookup | Paste handbook content | Knowledge base |
| Comp analysis | Attach a CSV or give its path, describe bands | Compensation data tool |
| People reports | Attach a data file or give its path | HRIS for live data |

## Connected tools

> See [CONNECTORS.md](CONNECTORS.md) for tool categories and `knowledge-work/caudra/tools.md` to check which tools are available.

Connect your tools for a richer experience:

| Category | Examples | What It Enables |
|---|---|---|
| **HRIS** | Workday, BambooHR, Rippling | Employee data, org structure, PTO balances |
| **ATS** | Greenhouse, Lever, Ashby | Candidate pipeline, interview schedules, offer tracking |
| **Compensation** | Pave, Radford | Market benchmarks, comp band data |
| **Chat** | Slack, Teams | Team announcements, candidate coordination |
| **Calendar** | Google Calendar, Microsoft 365 | Interview scheduling, onboarding calendar |
| **Email** | Gmail, Microsoft 365 | Offer letters, candidate communications |

See [CONNECTORS.md](CONNECTORS.md) for the full list of tool categories.

## Settings

To personalize these skills, ask the agent to save these details with the `memory` tool, such as in a `company-profile.md` note, or keep them in a `settings.local.json` file and give the agent its path:

```json
{
  "company": "Your Company",
  "headquarters": "City, State",
  "employeeCount": 500,
  "benefits": {
    "healthInsurance": "Provider Name",
    "pto": "Unlimited / X days",
    "parentalLeave": "X weeks"
  },
  "compensation": {
    "currency": "USD",
    "equityType": "RSU / Options",
    "vestingSchedule": "4 years, 1 year cliff"
  }
}
```

If you do not provide a file, the agent will ask for the details it needs.
