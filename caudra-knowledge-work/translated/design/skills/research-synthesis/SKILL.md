---
name: research-synthesis
description: Synthesize user research into themes, insights, and recommendations. Use when you have interview transcripts, survey results, usability test notes, support tickets, or NPS responses that need to be distilled into patterns, user segments, and prioritized next steps.
argument-hint: "<research data, transcripts, or survey results>"
---

<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# /knowledge-work:design-research-synthesis

> For tool categories and examples, see [CONNECTORS.md](../../CONNECTORS.md). Check which tools are available as `knowledge-work/caudra/tools.md` describes.

Synthesize user research data into actionable insights. Load `knowledge-work/design/user-research` with the `skill` tool for research methods, interview guides, and analysis frameworks.

## Usage

```
/knowledge-work:design-research-synthesis <research data, transcripts, or survey results>
```

## What I Accept

- Interview transcripts or notes
- Survey results (CSV, Excel, pasted data)
- Usability test recordings or notes
- Support tickets or feedback
- NPS/CSAT responses
- App store reviews

For project files, use `docs.read` in `code` for interview notes in Word and `sheet` for `.xlsx` survey data. Cite findings by participant code and source location. Keep identifying details out of shared summaries.

## Output

Use the requested format or the Markdown summary below. Use `drawing` in `code` for an editable journey map or storyboard. Load `slide-decks` for a research presentation or `typst` for a printable report. See `knowledge-work/caudra/output.md`.

```markdown
## Research Synthesis: [Study Name]
**Method:** [Interviews / Survey / Usability Test] | **Participants:** [X]
**Date:** [Date range] | **Researcher:** [Name]

### Executive Summary
[3-4 sentence overview of key findings]

### Key Themes

#### Theme 1: [Name]
**Prevalence:** [X of Y participants]
**Summary:** [What this theme is about]
**Supporting Evidence:**
- "[Quote]" — P[X]
- "[Quote]" — P[X]
**Implication:** [What this means for the product]

#### Theme 2: [Name]
[Same format]

### Insights → Opportunities

| Insight | Opportunity | Impact | Effort |
|---------|-------------|--------|--------|
| [What we learned] | [What we could do] | High/Med/Low | High/Med/Low |

### User Segments Identified
| Segment | Characteristics | Needs | Size |
|---------|----------------|-------|------|
| [Name] | [Description] | [Key needs] | [Rough %] |

### Recommendations
1. **[High priority]** — [Why, based on which findings]
2. **[Medium priority]** — [Why]
3. **[Lower priority]** — [Why]

### Questions for Further Research
- [What we still don't know]

### Methodology Notes
[How the research was conducted, any limitations or biases to note]
```

## Using connected tools

If a **user feedback tool** is connected:
- Pull support tickets, feature requests, and NPS responses to supplement research data
- Cross-reference themes with real user complaints and requests

If a **product analytics tool** is connected:
- Validate qualitative findings with usage data and behavioral metrics
- Quantify the impact of identified pain points

If a **knowledge base** is connected:
- Search for prior research studies and findings to compare against
- Publish the synthesis to your research repository

## Tips

1. **Include raw quotes** — Direct participant quotes make insights credible and memorable.
2. **Separate observations from interpretations** — "5 of 8 users clicked the wrong button" is an observation. "The button placement is confusing" is an interpretation.
3. **Quantify where possible** — "Most users" is vague. "7 of 10 users" is specific.
