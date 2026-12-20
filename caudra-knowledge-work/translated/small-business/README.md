<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# Small Business — Your AI Business Assistant

**By Anthropic**

One set of skills that gives the agent everything it needs to help run your small
business: 44 skills spanning finance, sales, marketing, operations, and
hiring, plus a router that understands plain English.

You don't need to memorize anything. Just tell the agent what you need — "I'm
stressed about making payroll," "a customer is angry," "who owes me money?" —
and it picks the right skill and walks you through it. Every skill pauses
before taking action: nothing sends, posts, or gets paid without your say-so.

> **Important**: These skills assist with small business workflows but do not
> provide financial, tax, legal, or HR advice. All outputs should be reviewed by
> you (and where appropriate, a qualified professional) before use.

---

## Getting started

1. Turn the pack on with `knowledge_work = true` under `[plugins.skill]` in
   `caudra.toml`.
2. Say **"get me started"** — a 15-minute setup connects your first two
   tools, proves value with one real run, learns your business, and captures
   your brand so every report comes out in your colors.
3. From then on, just describe what you need.

No tools connected yet? Every skill still works — from a CSV export, a
pasted email, a PDF you attach or name by its path, or plain conversation.
Connected tools (`knowledge-work/caudra/tools.md`) make it
deeper, never mandatory.

Added the same tool twice, say once in your global MCP config and once in
the project's? It is the same tool. Either entry works, the skills use
whichever is connected, and you never need to sign in to both.

---

## What you can say

**Money & cash**
- "Can I make payroll?" · "Cash forecast" · "Close the books"
- "Pay the bills" · "Who owes me money?" · "Taxes" / "1099s"
- "Build me a report" · "My recurring reports, on schedule"

**Sales & growth**
- "Find me customers" · "Who should I call?" · "Call list"
- "Write this outreach" · "Fill my funnel" · "Win back quiet customers"
- "Quote this job" / "proposal" / "RFP" · "Update the CRM"

**Marketing**
- "Is my marketing working?" · "Weekly growth brief"
- "Make the content" · "Run this brief" · "My ads" · "SEO"
- "What should I promote?"

**Customers & reputation**
- "What are customers saying?" · "A customer is upset"
- "Check my orders — anything about to blow up?"

**Operations & people**
- "Go through my email" · "Brief me" · "Monday brief"
- "Reorder" / "stock" · "Write a job post" · "Screen these applications"
- "Review this contract" · "Grants" / "government bids"

**Make it yours**
- "Update my brand" — your colors and logo on every page, from one link
- "Automate this" — turn a task you repeat into a named skill
- "Connect to my ERP" — connect a tool that has no MCP server of its own

## The 44 skills

Each one also runs as a command: `/knowledge-work:small-business-<skill>`,
such as `/knowledge-work:small-business-cash-flow-snapshot`.

**Finance (12):** ap-processor · cash-flow-snapshot · close-month ·
invoice-chase · month-end-prep · pay-the-bills · payroll-prep · plan-payroll
· report-builder · report-pack · tax-prep · tax-season-organizer

**Sales & leads (8):** call-list · crm-autopilot · grow-pipeline ·
lead-finder · lead-triage · outreach-composer · reactivate · speed-to-lead

**Marketing (8):** ad-manager · canva-creator · content-strategy ·
growth-pulse · marketing-monday · review-reputation · seo-ai-visibility ·
social-content-engine

**Customers & proposals (4):** contract-review · grant-rfp-writer ·
proposal-builder · ticket-deflector

**Operations & hiring (5):** hiring-screener · inbox-manager ·
inventory-planner · job-post-builder · restock

**Briefings (2):** business-pulse · monday-brief

**Setup & building (5):** smb-onboard · smb-router · brand-style ·
build-agent · build-connector

Eleven of these (like close-month and plan-payroll) are workflows that chain
other skills together with an approval checkpoint at every step.

---

## How it keeps you safe

- **Approval gates everywhere.** Nothing is sent, posted, paid, or written
  to your systems without an explicit yes. Coding bills and paying bills are
  two separate approvals. Payroll is staged; you press the button.
- **No invented numbers.** A figure that can't be read is reported as
  unreadable, never guessed.
- **Your data stays yours.** Skills read what they need for the run and
  write only what you approve.

---

**Current version:** 1.35.4 — 2026-12-16
