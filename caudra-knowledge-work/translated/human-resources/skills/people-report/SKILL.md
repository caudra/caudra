---
name: people-report
description: Generate headcount, attrition, diversity, or org health reports. Use when pulling a headcount snapshot for leadership, analyzing turnover trends by team, preparing diversity representation metrics, or assessing span of control and flight risk across the org.
argument-hint: "<report type — headcount, attrition, diversity, org health>"
---

<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# /knowledge-work:human-resources-people-report

> See [CONNECTORS.md](../../CONNECTORS.md) for tool categories and `knowledge-work/caudra/tools.md` to check and use connected tools.

Generate people analytics reports from your HR data. Analyze workforce data to surface trends, risks, and opportunities.

## Usage

```
/knowledge-work:human-resources-people-report <report type: headcount, attrition, diversity, org health>
```

## Report Types

**Headcount**: Current org snapshot — by team, location, level, tenure
**Attrition**: Turnover analysis — voluntary/involuntary, by team, trends
**Diversity**: Representation metrics — by level, team, pipeline
**Org Health**: Span of control, management layers, team sizes, flight risk

## Key Metrics

### Retention
- Overall attrition rate (voluntary + involuntary)
- Regrettable attrition rate
- Average tenure
- Flight risk indicators

### Diversity
- Representation by level, team, and function
- Pipeline diversity (hiring funnel by demographic)
- Promotion rates by group
- Pay equity analysis

### Engagement
- Survey scores and trends
- eNPS (Employee Net Promoter Score)
- Participation rates
- Open-ended feedback themes

### Productivity
- Revenue per employee
- Span of control efficiency
- Time to productivity for new hires

## Approach

1. Understand what question they're trying to answer
2. Identify the right data (a file, pasted data, or a read from the HRIS)
3. Analyze with appropriate statistical methods
4. Present findings with context and caveats
5. Recommend specific actions based on data

## What I Need From You

Attach a CSV, give its path, or describe your data. Helpful fields:
- Employee name/ID, department, team
- Title, level, location
- Start date, end date (if applicable)
- Manager, compensation (if relevant)
- Demographics (for diversity reports, if available)

## Output

```markdown
## People Report: [Type] — [Date]

### Executive Summary
[2-3 key takeaways]

### Key Metrics
| Metric | Value | Trend |
|--------|-------|-------|
| [Metric] | [Value] | [up/down/flat] |

### Detailed Analysis
[Charts, tables, and narrative for the specific report type]

### Recommendations
- [Data-driven recommendation]
- [Action item]

### Methodology
[How the numbers were calculated, any caveats]
```

Draw trends with `render.chart` and sortable breakdowns with `render.table` in `code`. Load `typst` for a printable report or `slide-decks` for a presentation (`knowledge-work/caudra/output.md`). Show aggregates, not individual employees' records.

## Using connected tools

In Plan mode, the main agent records intended changes in the session plan and waits for Build mode before writing. A delegated task returns its draft instead.

If the **HRIS** is connected:
- Pull live employee data — headcount, tenure, department, level
- Generate reports without needing a CSV file

If **chat** is connected:
- Offer to share the report summary in a relevant channel
