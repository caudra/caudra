<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# Marketing

Marketing skills for Caudra. Content creation, campaign planning, brand voice management, competitive analysis, and performance reporting.

## Installation

Set `knowledge_work = true` under `[plugins.skill]` in `caudra.toml`.

## Commands

| Command | Description |
|---|---|
| `/knowledge-work:marketing-draft-content` | Draft blog posts, social media, email newsletters, landing pages, press releases, and case studies |
| `/knowledge-work:marketing-campaign-plan` | Generate a full campaign brief with objectives, channels, content calendar, and success metrics |
| `/knowledge-work:marketing-brand-review` | Review content against your brand voice, style guide, and messaging pillars |
| `/knowledge-work:marketing-competitive-brief` | Research competitors and generate a positioning and messaging comparison |
| `/knowledge-work:marketing-performance-report` | Build a marketing performance report with key metrics, trends, and optimization recommendations |
| `/knowledge-work:marketing-seo-audit` | Run a comprehensive SEO audit — keyword research, on-page analysis, content gaps, technical checks, and competitor comparison |
| `/knowledge-work:marketing-email-sequence` | Design and draft multi-email sequences for nurture flows, onboarding, drip campaigns, and more |

## Skills

| Skill | Description |
|---|---|
| `knowledge-work/marketing/content-creation` | Content type templates, writing best practices by channel, SEO fundamentals, headline formulas, and CTA guidance |
| `knowledge-work/marketing/campaign-plan` | Campaign frameworks, channel selection, content calendar creation, budget allocation, and success metrics |
| `knowledge-work/marketing/brand-review` | Brand voice documentation, voice attributes, tone adaptation, style guide enforcement, and terminology management |
| `knowledge-work/marketing/competitive-brief` | Competitive research methodology, messaging comparison, content gap analysis, positioning, and battlecard creation |
| `knowledge-work/marketing/performance-report` | Key metrics by channel, reporting templates, trend analysis, attribution modeling, and optimization frameworks |

## Example Workflows

### Drafting a Blog Post

```
> /knowledge-work:marketing-draft-content
Type: blog post
Topic: How AI is transforming B2B marketing
Audience: Marketing directors at mid-market SaaS companies
Key messages: AI saves time on repetitive tasks, improves personalization, requires human oversight
Tone: Authoritative but approachable
Length: 1200 words
```

The agent will generate a structured blog post draft with an engaging headline, introduction with a hook, organized sections, SEO-optimized subheadings, and a clear call to action.

### Planning a Campaign

```
> /knowledge-work:marketing-campaign-plan
Goal: Drive 500 signups for our new product launch
Audience: Technical decision-makers at enterprise companies
Timeline: 6 weeks
Budget range: $20,000-$30,000
```

The agent will produce a campaign brief covering objectives, audience segmentation, key messages, channel strategy, a week-by-week content calendar, and KPIs to track.

### Reviewing Content Against Brand Guidelines

```
> /knowledge-work:marketing-brand-review
[paste your draft content]
```

If your brand style guide is saved in memory, the agent will check your content against voice, tone, terminology, and messaging pillars. If not, the agent will ask about your guidelines or provide a generic review for clarity, consistency, and professionalism.

## Configuration

Ask the agent to save your brand voice, style guide, and target personas with the `memory` tool, such as in a `brand-voice.md` note, for personalized output. This allows commands like `/knowledge-work:marketing-draft-content` and `/knowledge-work:marketing-brand-review` to automatically apply your brand standards without prompting each time.

## Connected tools

> For tool categories and examples, see [CONNECTORS.md](CONNECTORS.md). Check which tools are available as `knowledge-work/caudra/tools.md` describes.

Examples of tools you can use with these skills:

- **Slack** — Share drafts, reports, and briefs with your team
- **Canva** — Create and edit design assets
- **Figma** — Access design files and brand assets
- **HubSpot** — Pull campaign data, manage contacts, and track marketing automation
- **Amplitude** — Pull product analytics and user behavior data for performance reporting
- **Notion** — Access briefs, style guides, and campaign documents
- **Ahrefs** — SEO keyword research, backlink analysis, and site audits
- **Similarweb** — Competitive traffic analysis and market benchmarking
- **Klaviyo** — Draft and review email marketing sequences and campaigns
- **Supermetrics** — Pull marketing data from multiple platforms for analytics and reporting
