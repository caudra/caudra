<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# Legal Productivity Skills

These skills help in-house legal teams automate contract review, NDA triage, compliance workflows, legal briefings, and templated responses -- all configurable to your organization's specific playbook and risk tolerances.

> **Disclaimer:** These skills assist with legal workflows but do not provide legal advice. Always verify conclusions with qualified legal professionals. AI-generated analysis should be reviewed by licensed attorneys before being relied upon for legal decisions. The default playbook examples in these skills reflect U.S. legal positions and jurisdictions (Delaware, New York, California). If you operate under different legal systems (EU, UK, Netherlands, Australia, etc.), you must customize the playbook in `legal.local.md` to reflect your jurisdiction's specific legal requirements, standard contract terms, and compliance obligations before relying on the analysis.

## Target Personas

- **Commercial Counsel** -- Contract negotiation, vendor management, deal support
- **Product Counsel** -- Product reviews, terms of service, privacy policies, IP matters
- **Privacy / Compliance** -- Data protection regulations, DPA reviews, data subject requests, regulatory monitoring
- **Litigation Support** -- Discovery holds, document review prep, case briefings

## Installation

Set `knowledge_work = true` under `[plugins.skill]` in `caudra.toml`.

## Quick Start

### 1. Enable the pack

Set `knowledge_work = true` under `[plugins.skill]` in `caudra.toml`.

### 2. Configure your playbook

Create a local settings file to define your organization's standard positions. This is where you encode your team's negotiation playbook, risk tolerances, and standard terms.

Keep the playbook in `legal.local.md` in your project, or give the agent its path:

```markdown
# Legal Playbook Configuration

## Contract Review Positions

### Limitation of Liability
- Standard position: Mutual cap at 12 months of fees paid/payable
- Acceptable range: 6-24 months of fees
- Escalation trigger: Uncapped liability, consequential damages inclusion

### Indemnification
- Standard position: Mutual indemnification for IP infringement and data breach
- Acceptable: Indemnification limited to third-party claims only
- Escalation trigger: Unilateral indemnification obligations, uncapped indemnification

### IP Ownership
- Standard position: Each party retains pre-existing IP; customer owns customer data
- Escalation trigger: Broad IP assignment clauses, work-for-hire provisions for pre-existing IP

### Data Protection
- Standard position: Require DPA for any personal data processing
- Requirements: Sub-processor notification, data deletion on termination, breach notification within 72 hours
- Escalation trigger: No DPA offered, cross-border transfer without safeguards

### Term and Termination
- Standard position: Annual term with 30-day termination for convenience
- Acceptable: Multi-year with termination for convenience after initial term
- Escalation trigger: Auto-renewal without notice period, no termination for convenience

### Governing Law
- Preferred: [Your jurisdiction]
- Acceptable: Major commercial jurisdictions (NY, DE, CA, England & Wales)
- Escalation trigger: Non-standard jurisdictions, mandatory arbitration in unfavorable venue

## NDA Defaults
- Mutual obligations required
- Term: 2-3 years standard, 5 years for trade secrets
- Standard carveouts: independently developed, publicly available, rightfully received from third party
- Residuals clause: acceptable if narrowly scoped

## Response Templates
Configure paths to your template files or define inline templates for common inquiries.
```

### 3. Connect your tools

You can connect tools such as Slack, Box, Egnyte, Atlassian, and Microsoft 365. See [CONNECTORS.md](CONNECTORS.md) for the full list of supported categories and options.

## Commands

### `/knowledge-work:legal-review-contract` -- Contract Review Against Playbook

Review a contract against your organization's negotiation playbook. Flags deviations, generates redlines, and provides business impact analysis.

```
/knowledge-work:legal-review-contract
```

Accepts: a file attachment or path, URL, or pasted contract text. Will ask for context (your side, deadline, focus areas) and review clause-by-clause against your configured playbook.

### `/knowledge-work:legal-triage-nda` -- NDA Pre-Screening

Rapid triage of incoming NDAs against standard criteria. Categorizes as GREEN (standard approval), YELLOW (counsel review), or RED (significant issues).

```
/knowledge-work:legal-triage-nda
```

### `/knowledge-work:legal-vendor-check` -- Vendor Agreement Status

Check the status of existing agreements with a vendor across your connected systems.

```
/knowledge-work:legal-vendor-check [vendor name]
```

Reports on existing NDAs, MSAs, DPAs, expiration dates, and key terms.

### `/knowledge-work:legal-brief` -- Legal Team Briefing

Generate contextual briefings for your legal work.

```
/knowledge-work:legal-brief daily          # Morning brief of legal-relevant items
/knowledge-work:legal-brief topic [query]  # Research brief on a specific legal question
/knowledge-work:legal-brief incident       # Rapid brief on a developing situation
```

### `/knowledge-work:legal-legal-response` -- Generate Templated Response

Generate a response from your configured templates for common inquiry types.

```
/knowledge-work:legal-legal-response [inquiry-type]
```

Supported inquiry types include: data subject request, discovery hold, vendor question, NDA request, and custom categories you define.

## Skills

| Skill | Description |
|-------|-------------|
| `knowledge-work/legal/review-contract` | Playbook-based contract analysis, deviation classification, redline generation |
| `knowledge-work/legal/triage-nda` | NDA screening criteria, classification rules, routing recommendations |
| `knowledge-work/legal/compliance-check` | Privacy regulations (GDPR, CCPA), DPA review, data subject requests |
| `knowledge-work/legal/legal-response` | Template management, response categories, escalation triggers |
| `knowledge-work/legal/legal-risk-assessment` | Risk severity framework, classification levels, escalation criteria |
| `knowledge-work/legal/meeting-briefing` | Meeting prep methodology, context gathering, action item tracking |

## Example Workflows

### Contract Review

1. Receive a vendor contract via email
2. Run `/knowledge-work:legal-review-contract` and attach the document or give its path
3. Provide context: "We are the customer, need to close by end of quarter, focus on data protection and liability"
4. Receive clause-by-clause analysis with GREEN/YELLOW/RED flags
5. Get specific redline language for YELLOW and RED items
6. Share the analysis with your deal team

### NDA Triage

1. Sales team sends an NDA from a new prospect
2. Run `/knowledge-work:legal-triage-nda` and paste the NDA, attach it, or give its path
3. Get instant classification: GREEN (route for signature), YELLOW (specific issues to review), or RED (needs full counsel review)
4. For GREEN NDAs, approve directly; for YELLOW/RED, address flagged issues

### Daily Brief

1. Start your morning with `/knowledge-work:legal-brief daily`
2. Get a summary of overnight contract requests, compliance questions, upcoming deadlines, and calendar items needing legal prep
3. Prioritize your day based on urgency and deadlines

### Vendor Check

1. Business team asks about a new engagement with an existing vendor
2. Run `/knowledge-work:legal-vendor-check Acme Corp`
3. See existing agreements, expiration dates, and key terms at a glance
4. Know immediately whether you need a new NDA or can proceed under existing terms

## Connected tools

> See [CONNECTORS.md](CONNECTORS.md) for tool categories and `knowledge-work/caudra/tools.md` to check which tools are available.

These skills work with these kinds of tools:

| Category | Examples | Purpose |
|----------|----------|---------|
| Chat | Slack, Teams | Team requests, notifications, triage |
| Cloud storage | Box, Egnyte | Playbooks, templates, precedents |
| Office suite | Microsoft 365 | Email, calendar, documents |
| Project tracker | Atlassian (Jira/Confluence) | Matter tracking, tasks |

See [CONNECTORS.md](CONNECTORS.md) for the full list of tool categories, including CLM, CRM, e-signature, and additional options.

Add MCP servers in `~/.config/caudra/mcp.toml` or the project’s `.caudra/mcp.toml`. A Jira Cloud matter tracker can instead be a connection on the web UI's Integrations page. If tools are unavailable, the agent notes the gaps and suggests manual checks.

## Customization

### Playbook Configuration

Your playbook is the heart of the contract review system. Define your positions in `legal.local.md`:

- **Standard positions**: Your preferred contract terms
- **Acceptable ranges**: What you can agree to without escalation
- **Escalation triggers**: Terms that require senior review or outside counsel

### Response Templates

Define templates for common inquiries. Templates support variable substitution and include built-in escalation triggers for situations that should not use a templated response.

### Risk Framework

Customize the risk assessment matrix to match your organization's risk appetite and classification scheme.

## File Structure

```
legal/
├── CONNECTORS.md
├── LICENSE
├── README.md
└── skills/
    ├── brief/SKILL.md
    ├── compliance-check/SKILL.md
    ├── legal-response/SKILL.md
    ├── legal-risk-assessment/SKILL.md
    ├── meeting-briefing/SKILL.md
    ├── review-contract/SKILL.md
    ├── signature-request/SKILL.md
    ├── triage-nda/SKILL.md
    └── vendor-check/SKILL.md
```
