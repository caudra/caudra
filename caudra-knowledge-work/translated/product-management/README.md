<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# Product Management

Product management skills for Caudra. They cover the full PM workflow: writing feature specs, managing roadmaps, communicating with stakeholders, synthesizing user research, analyzing competitors, and tracking product metrics.

## Installation

Set `knowledge_work = true` under `[plugins.skill]` in `caudra.toml`.

## What It Does

These skills give you an AI-powered product management partner that can help with:

- **Feature Specs & PRDs** — Generate structured product requirements documents from a problem statement or feature idea. Includes user stories, requirements prioritization, success metrics, and scope management.
- **Roadmap Planning** — Create, update, and reprioritize your product roadmap. Supports Now/Next/Later, quarterly themes, and OKR-aligned formats with dependency mapping.
- **Stakeholder Updates** use connected tools to draft status reports for executives, engineers or customers.
- **User Research Synthesis** — Turn interview notes, survey data, and support tickets into structured insights. Identifies themes, builds personas, and surfaces opportunity areas with supporting evidence.
- **Competitive Analysis** — Research competitors and generate briefs with feature comparisons, positioning analysis, and strategic implications.
- **Metrics Review** — Analyze product metrics, identify trends, compare against targets, and surface actionable insights.
- **Product Brainstorming** — Explore problem spaces, generate ideas, and stress-test product thinking with a sharp sparring partner. Supports divergent ideation, assumption testing, and strategy exploration using frameworks like How Might We, Jobs-to-be-Done, First Principles, and Opportunity Solution Trees.

## Commands

| Command | What It Does |
|---|---|
| `/knowledge-work:product-management-write-spec` | Write a feature spec or PRD from a problem statement |
| `/knowledge-work:product-management-roadmap-update` | Update, create, or reprioritize your roadmap |
| `/knowledge-work:product-management-stakeholder-update` | Generate a stakeholder update (weekly, monthly, launch) |
| `/knowledge-work:product-management-synthesize-research` | Synthesize user research from interviews, surveys, and tickets |
| `/knowledge-work:product-management-competitive-brief` | Create a competitive analysis brief |
| `/knowledge-work:product-management-metrics-review` | Review and analyze product metrics |
| `/knowledge-work:product-management-product-brainstorming` | Brainstorm a product idea, problem space, or strategic question with a thinking partner |

## Skills

| Skill | What It Covers |
|---|---|
| `knowledge-work/product-management/write-spec` | PRD structure, user stories, requirements categorization, acceptance criteria |
| `knowledge-work/product-management/roadmap-update` | Prioritization frameworks (RICE, MoSCoW), roadmap formats, dependency mapping |
| `knowledge-work/product-management/stakeholder-update` | Update templates by audience, risk communication, decision documentation |
| `knowledge-work/product-management/synthesize-research` | Thematic analysis, affinity mapping, persona development, opportunity sizing |
| `knowledge-work/product-management/competitive-brief` | Feature comparison matrices, positioning analysis, win/loss analysis |
| `knowledge-work/product-management/metrics-review` | Product metrics hierarchy, goal setting (OKRs), dashboard design, review cadences |
| `knowledge-work/product-management/product-brainstorming` | Brainstorming modes (problem exploration, solution ideation, assumption testing, strategy), PM frameworks, session structure, thinking partner behaviors |

## Example Workflows

### Writing a PRD

```
You: /knowledge-work:product-management-write-spec
Agent: What feature or problem are you speccing out?
You: We need to add SSO support for enterprise customers
Agent: [Asks about target users, constraints, success metrics]
Agent: [Generates full PRD with problem statement, user stories, requirements, success metrics, open questions]
```

### Preparing a Stakeholder Update

```
You: /knowledge-work:product-management-stakeholder-update
Agent: What type of update? (weekly, monthly, launch, ad-hoc)
You: Weekly update for the exec team
Agent: [Pulls context from project management tool, chat, and docs]
Agent: [Generates executive summary with progress, decisions, risks, and next milestones]
```

### Synthesizing User Research

```
You: /knowledge-work:product-management-synthesize-research
Agent: What research do you want to synthesize? You can paste interview notes, attach files or give their paths, or I can pull from connected tools.
You: [Pastes 8 interview transcripts]
Agent: [Identifies themes, patterns, and insights across interviews]
Agent: [Generates synthesis with key findings, personas, opportunity areas, and evidence]
```

### Brainstorming a Product Idea

```
You: /knowledge-work:product-management-product-brainstorming Should we add AI-powered search to our product?
Agent: Before we jump to AI search — what problem are your users hitting with search today?
You: They can't find things. Support tickets about "can't find X" are our #2 category.
Agent: That's a discovery problem, not necessarily a search technology problem. Let me push on this...
Agent: [Explores whether the issue is search quality, information architecture, or content discoverability]
Agent: [Generates 5 distinct approaches ranging from better taxonomy to AI search to guided navigation]
Agent: [Challenges assumptions, suggests cheapest experiment to test the riskiest one]
```

### Competitive Analysis

```
You: /knowledge-work:product-management-competitive-brief
Agent: Which competitor(s) or feature area do you want to analyze?
You: Compare our onboarding flow to [competitor A] and [competitor B]
Agent: [Researches competitor onboarding approaches]
Agent: [Generates brief with feature comparison, strengths/weaknesses, and strategic implications]
```

## Data Sources

> For tool categories and examples, see [CONNECTORS.md](CONNECTORS.md). Check which tools are available as `knowledge-work/caudra/tools.md` describes.

Name the team and project whose roadmap or backlog you want to use. You can use a saved Jira or forge connection, another connected tracker or an export.

**Example tools:**
- Chat (Slack) for team context and stakeholder threads
- Project tracker (Linear, Asana, monday.com, ClickUp, Atlassian) for roadmap integration, ticket context, and status tracking
- Knowledge base (Notion) for existing specs, research, and meeting notes
- Design (Figma) for design context and handoff
- Product analytics (Amplitude, Pendo) for usage data, metrics, and behavioral analysis
- User feedback (Intercom) for support tickets, feature requests, and user conversations
- Meeting transcription (Fireflies) for meeting notes and discussion context

**Additional options:**
- See [CONNECTORS.md](CONNECTORS.md) for alternative tools in each category
