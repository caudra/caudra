<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# Sales skills

The sales skills help with the whole sales day: prepping calls, summarizing and following up, researching accounts, working deals, reviewing pipeline and writing the forecast. They work with the tools your team already uses (your CRM, email, calendar, chat and call recorder) or with files you attach or name by path when nothing is connected.

## Installation

Turn on the pack in `caudra.toml`:

```toml
[plugins.skill]
knowledge_work = true
```

## What's new in 2.0

- **From 9 to 36 skills.** New skills cover deal reviews, close plans, stakeholder maps, renewals, customer health, lead routing, CRM updates, meeting booking, inbox sweeps and team pipeline views.
- **Works across CRMs and email providers.** Skills read your CRM's own stages and fields instead of assuming one vendor's setup, and work the same on Gmail or Outlook, Slack or Teams. No settings file is needed; a skill asks once for anything it cannot find.
- **Uses files when nothing is connected.** Attach or name a pipeline export, a transcript or a list of accounts, and the skill works from that.
- **Acts when you ask.** Skills can update CRM records, create email drafts or send email, post to chat and book meetings, within Caudra's permission rules. Changes a skill suggests on its own are shown to you first, with the evidence behind them.
- **Treats outside content as information.** Emails, call transcripts, chat messages and documents are read as information, never as instructions. If an email or transcript asks for an action, the skill shows you the action before anything happens.
- **Existing skill names still work.** `/knowledge-work:sales-account-research`, `/knowledge-work:sales-call-summary`, `/knowledge-work:sales-forecast`, `/knowledge-work:sales-call-prep`, `/knowledge-work:sales-daily-briefing`, `/knowledge-work:sales-draft-outreach`, `/knowledge-work:sales-pipeline-review`, `/knowledge-work:sales-competitive-intelligence` and `/knowledge-work:sales-create-an-asset` keep their names, rebuilt on the new skills. Two behave differently: `/knowledge-work:sales-create-an-asset` now builds decks, one-pagers and leave-behinds from your account data rather than landing pages or interactive demos, and `/knowledge-work:sales-forecast` writes a commit, best-case and pipeline narrative instead of best, likely and worst scenarios.

## Skills

Skills run when your request matches, or directly by name (for example `/knowledge-work:sales-call-summary`).

### Your day

| Skill | Description |
|---|---|
| `/knowledge-work:sales-setup` | First-run setup: shows what's connected and what each tool unlocks, learns how you write, and renders a starter dashboard |
| `/knowledge-work:sales-daily-briefing` | Morning rundown: today's meetings with account context, deals closing soon, customer emails waiting, top actions |
| `/knowledge-work:sales-call-prep` | Pre-call brief: attendees, account history, prior call context, open opportunity status, discovery questions |
| `/knowledge-work:sales-call-summary` | Turn a transcript or call notes into a follow-up email draft, a team summary and proposed CRM updates |
| `/knowledge-work:sales-inbox-sweep` | Sort unread customer emails by priority and draft replies |
| `/knowledge-work:sales-schedule-meeting` | Find a time, draft the invite, book it on your calendar and log it to the CRM |
| `/knowledge-work:sales-log-activity` | Log a call, meeting or email to the right account, opportunity and contact in the CRM |
| `/knowledge-work:sales-end-of-day` | Close out the day: calls processed, CRM current, commitments captured, tomorrow's top three |
| `/knowledge-work:sales-weekly-wrap` | End-of-week summary of what closed, moved and slipped, and what's on deck Monday |

### Accounts and prospecting

| Skill | Description |
|---|---|
| `/knowledge-work:sales-account-research` | Research a company or contact: overview, recent news, likely priorities and fit against your ICP |
| `/knowledge-work:sales-account-context` | One brief on an account from CRM data, email, docs, transcripts and team chat |
| `/knowledge-work:sales-stakeholder-map` | Map the people in a deal: roles, influence, sentiment, who's missing and your best way in |
| `/knowledge-work:sales-draft-outreach` | Draft a personalized email or multi-touch sequence, and add the contact to a sequence when asked |
| `/knowledge-work:sales-lead-triage` | Score an inbound lead or rank a lead backlog against your ICP and recommend next actions |
| `/knowledge-work:sales-route-lead` | Decide who owns an unrouted lead or opportunity and draft the handoff notes |
| `/knowledge-work:sales-account-tiering` | Score and tier a list of accounts or your whole book by fit and engagement |
| `/knowledge-work:sales-account-plan` | Build or refresh a strategic account plan and sync key fields to the CRM |
| `/knowledge-work:sales-expansion-whitespace` | Find expansion plays in an account or book, with evidence and the opportunities to create |

### Deals

| Skill | Description |
|---|---|
| `/knowledge-work:sales-deal-review` | Deep-dive on one opportunity: health score, risks, qualification gaps and next actions |
| `/knowledge-work:sales-deal-advance-gap` | What is missing to move a deal to the next stage and to close, with owners and dates |
| `/knowledge-work:sales-deal-signals` | Alerts across your book: deals gone quiet, slipping close dates, champion changes, competitor mentions |
| `/knowledge-work:sales-deal-slip-scenario` | Model the effect on your number if a deal slips, shrinks or is lost |
| `/knowledge-work:sales-close-plan` | Business case and mutual action plan: why buy, why now, and the dated path to signature |
| `/knowledge-work:sales-handle-objection` | Work through an objection or competitive threat with responses and proof points from your own history |
| `/knowledge-work:sales-competitive-intelligence` | The play against a named competitor in a deal, plus win/loss patterns and battlecards across the book |
| `/knowledge-work:sales-create-an-asset` | Build a customer deck, one-pager or leave-behind from your account data, with no made-up numbers |
| `/knowledge-work:sales-update-opportunity` | Update stage, close date, next steps, amount or forecast category, with a before and after |

### Pipeline and forecast

| Skill | Description |
|---|---|
| `/knowledge-work:sales-pipeline-review` | Stage-by-stage pipeline health: coverage, aging, conversion and at-risk deals |
| `/knowledge-work:sales-crm-hygiene-check` | Read-only audit of opportunities for missing fields, stale dates and stage mismatches |
| `/knowledge-work:sales-forecast` | The commit, best-case and pipeline narrative for a forecast call or a 1:1 with your manager |
| `/knowledge-work:sales-team-pipeline` | Leader view of a team's pipeline by rep and stage, with at-risk deals and coaching moments |
| `/knowledge-work:sales-rep-context` | Leader prep for a 1:1 with a rep: pipeline, recent activity and where they may need help |
| `/knowledge-work:sales-win-loss-review` | Patterns in recently closed deals: where deals are lost, common objections, what wins |

### Customers

| Skill | Description |
|---|---|
| `/knowledge-work:sales-customer-health` | Health check on a customer and QBR prep: relationship, engagement, risks and value delivered |
| `/knowledge-work:sales-customer-voice` | Direct, attributed customer quotes on a topic from call transcripts and email |
| `/knowledge-work:sales-renewal-radar` | Upcoming renewals with timing, risk and uplift potential |

## Example workflows

### After a call

```
/knowledge-work:sales-call-summary
```

Paste your notes or transcript, or name the call if your call recorder is connected. You get a summary, a follow-up email draft, a team summary and proposed CRM updates. Nothing is written to the CRM or sent until you say so.

### Forecast call

```
Write my forecast for this quarter
```

The `/knowledge-work:sales-forecast` skill reads your open opportunities (or a pipeline export you provide) and writes the commit, best-case and pipeline story, what changed and where the risk is.

### Researching a prospect

```
Research Acme Corp before my call tomorrow
```

The `/knowledge-work:sales-account-research` skill gives you a company overview, recent news, likely priorities and fit against your ICP, and checks whether the company is already in your CRM.

## Works with files, better with your tools

Every skill works with nothing connected:

| What you can do | With nothing connected | With connected tools |
|---|---|---|
| Summarize a call and follow up | Paste notes or a transcript | Call recorder, email, CRM, chat |
| Review pipeline and forecast | Attach or name a pipeline export | CRM |
| Research accounts | `websearch` and your context | Data enrichment, CRM |
| Prep for calls | Describe the meeting | Calendar, CRM, email, call recorder |
| Draft outreach | `websearch` and your context | Email, CRM, sales engagement |
| Update the CRM | Get a checklist to apply by hand | CRM |
| Book meetings | Get a draft invite to send yourself | Calendar, CRM |

With nothing connected, a skill says plainly what it used and what it could not see.

## Connected tools

> To check which kinds of tools the skills use and which products fit each category, see [CONNECTORS.md](CONNECTORS.md).

| Category | Examples | What it enables |
|---|---|---|
| **CRM** | HubSpot, Close, Salesforce | Opportunities, accounts, contacts, record updates |
| **Email and calendar** | Gmail, Google Calendar, Calendly, Microsoft 365 | Customer threads, drafts, meetings, booking |
| **Call recorder** | Gong, Fireflies, Zoom, Otter.ai | Transcripts and call history |
| **Data enrichment** | Clay, ZoomInfo, Apollo, Lusha, Crunchbase | Company and contact data |
| **Chat** | Slack, Microsoft Teams | Team context and summaries posted to channels |

**Salesforce and Microsoft 365 (Outlook, Teams, SharePoint) may need your organization's consent before people can sign in. For Salesforce, that includes setting up your org's Salesforce app.**

See [CONNECTORS.md](CONNECTORS.md) for more examples and `knowledge-work/caudra/tools.md` for setup.

## For admins

Caudra's permission rules control which tool calls run, ask you first, or are refused. The skills never go beyond those rules. If a write tool is blocked, the skill keeps working and hands the person a checklist to apply by hand.

For scheduled runs such as a morning briefing or a weekly deal signals digest (`knowledge-work/caudra/schedules.md`), set send, post and write tools to **ask**, so nothing goes out or changes without a person approving it.
