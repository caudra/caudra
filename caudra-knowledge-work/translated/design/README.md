<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# Design

Design productivity skills for Caudra. They help with design critique, system management, UX writing, accessibility, research synthesis, and developer handoff. Works with any design team — standalone with your input, supercharged when you connect Figma and other tools.

## Installation

Set `knowledge_work = true` under `[plugins.skill]` in `caudra.toml`.

## Commands

Explicit workflows you invoke with a slash command:

| Command | Description |
|---|---|
| `/knowledge-work:design-design-critique` | Get structured design feedback — usability, visual hierarchy, accessibility, and consistency |
| `/knowledge-work:design-design-system` | Audit, document, or extend your design system — components, tokens, patterns |
| `/knowledge-work:design-design-handoff` | Generate developer handoff specs — measurements, tokens, states, interactions, and edge cases |
| `/knowledge-work:design-ux-copy` | Write or review UX copy — microcopy, error messages, empty states, onboarding flows |
| `/knowledge-work:design-accessibility-review` | Run an accessibility audit — WCAG compliance, color contrast, screen reader, and keyboard navigation |
| `/knowledge-work:design-research-synthesis` | Synthesize user research — interviews, surveys, usability tests into actionable insights |

Describe your design, attach screenshots, or share a live page or connected design file for inspection.

## Skills

Domain knowledge the agent uses automatically when relevant:

| Skill | Description |
|---|---|
| `knowledge-work/design/design-critique` | Evaluate designs for usability, visual hierarchy, consistency, and adherence to design principles |
| `knowledge-work/design/design-system` | Manage design tokens, component libraries, and pattern documentation |
| `knowledge-work/design/ux-copy` | Write effective microcopy — clear, concise, consistent, and brand-aligned |
| `knowledge-work/design/accessibility-review` | Audit designs and code for WCAG 2.1 AA compliance |
| `knowledge-work/design/user-research` | Plan, conduct, and synthesize user research — interviews, surveys, usability testing |
| `knowledge-work/design/design-handoff` | Create comprehensive developer handoff documentation from designs |

## Example Workflows

### Getting Design Feedback

```
/knowledge-work:design-design-critique
```

Share a Figma link, screenshot, or describe your design. Get structured feedback on usability, visual hierarchy, consistency, and accessibility.

### Auditing Your Design System

```
/knowledge-work:design-design-system audit
```

I'll review your component library for consistency, completeness, and naming conventions. Get a report with specific improvement recommendations.

### Writing UX Copy

```
/knowledge-work:design-ux-copy error messages for payment flow
```

Get context-appropriate copy with tone guidance, alternatives, and localization notes.

### Developer Handoff

```
/knowledge-work:design-design-handoff
```

Share a Figma link and get a complete spec: measurements, design tokens, component states, interaction notes, and edge cases.

### Accessibility Check

```
/knowledge-work:design-accessibility-review
```

Share a design or URL. Get a WCAG 2.1 AA compliance report with specific issues, severity, and remediation steps.

### Synthesizing Research

```
/knowledge-work:design-research-synthesis
```

Attach interview transcripts, survey results, or usability test notes, or name their paths. Get themes, insights, and prioritized recommendations.

## Standalone + Supercharged

Every command and skill works without a connection:

| What You Can Do | Standalone | Supercharged With |
|-----------------|------------|-------------------|
| Design critique | Describe or screenshot | Figma or a live browser preview |
| Design system | Describe your system | Figma (audit component library) |
| Handoff specs | Describe or screenshot | Figma (exact measurements, tokens) |
| UX copy | Describe the context | Knowledge base (brand voice guidelines) |
| Accessibility | Describe or screenshot | Browser checks for keyboard navigation and focus |
| Research synthesis | Paste transcripts | User feedback tools (pull raw data) |

## Connected tools

> For tool categories and examples, see [CONNECTORS.md](CONNECTORS.md). Check which tools are available as `knowledge-work/caudra/tools.md` describes.

Connect your tools for a richer experience:

| Category | Examples | What It Enables |
|---|---|---|
| **Design tool** | Figma | Pull designs, inspect components, access design tokens |
| **User feedback** | Intercom, Productboard | Raw feedback, feature requests, NPS data |
| **Project tracker** | Linear, Asana, Jira | Link designs to tickets, track implementation |
| **Knowledge base** | Notion | Brand guidelines, design principles, research repository |
| **Product analytics** | Amplitude, Mixpanel | Usage data for research synthesis and design decisions |

See [CONNECTORS.md](CONNECTORS.md) for more examples.
