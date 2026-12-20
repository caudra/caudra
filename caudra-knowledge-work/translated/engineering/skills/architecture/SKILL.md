---
name: architecture
description: Create or evaluate an architecture decision record (ADR). Use when choosing between technologies (e.g., Kafka vs SQS), documenting a design decision with trade-offs and consequences, reviewing a system design proposal, or designing a new component from requirements and constraints.
argument-hint: "<decision or system to design>"
---

<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# /knowledge-work:engineering-architecture

> See [CONNECTORS.md](../../CONNECTORS.md) for tool categories and `knowledge-work/caudra/tools.md` to check and use connected tools.

Create an Architecture Decision Record (ADR) or evaluate a system design.

## Usage

```
/knowledge-work:engineering-architecture <decision or system to design>
```

## Modes

**Create an ADR**: "Should we use Kafka or SQS for our event bus?"
**Evaluate a design**: "Review this microservices proposal"
**System design**: "Design the notification system for our app"

Load `knowledge-work/engineering/system-design` with the `skill` tool for detailed frameworks on requirements gathering, scalability analysis, and trade-off evaluation.

## Output — ADR Format

Follow the requested format. By default, write the ADR in Markdown with Mermaid for simple diagrams. Use `drawing` in `code` for an editable Excalidraw architecture diagram. For a printable ADR or RFC, load `typst`. See `knowledge-work/caudra/output.md`.

```markdown
# ADR-[number]: [Title]

**Status:** Proposed | Accepted | Deprecated | Superseded
**Date:** [Date]
**Deciders:** [Who needs to sign off]

## Context
[What is the situation? What forces are at play?]

## Decision
[What is the change we're proposing?]

## Options Considered

### Option A: [Name]
| Dimension | Assessment |
|-----------|------------|
| Complexity | [Low/Med/High] |
| Cost | [Assessment] |
| Scalability | [Assessment] |
| Team familiarity | [Assessment] |

**Pros:** [List]
**Cons:** [List]

### Option B: [Name]
[Same format]

## Trade-off Analysis
[Key trade-offs between options with clear reasoning]

## Consequences
- [What becomes easier]
- [What becomes harder]
- [What we'll need to revisit]

## Action Items
1. [ ] [Implementation step]
2. [ ] [Follow-up]
```

## Using connected tools

In Plan mode, the main agent records intended changes in the session plan and waits for Build mode before writing. A delegated task returns its draft instead.

If the **knowledge base** is connected:
- Search for prior ADRs and design docs
- Find relevant technical context

If the **project tracker** is connected:
- Link to related epics and tickets
- Create implementation tasks only on request, in the agreed project. Use `board` in `code` for personal cards if that is the requested destination.

## Tips

1. **State constraints upfront** — "We need to ship in 2 weeks" or "Must handle 10K rps" shapes the answer.
2. **Name your options** — Even if you're leaning one way, I'll give a more balanced analysis with explicit alternatives.
3. **Include non-functional requirements** — Latency, cost, team expertise, and maintenance burden matter as much as features.
