# Data Analyst

Data analyst skills for Caudra: SQL queries, data exploration, visualization, dashboards, and insight generation. Works with any data warehouse, any SQL dialect, and any analytics stack.

## Installation

Set `knowledge_work = true` under `[plugins.skill]` in `caudra.toml`.

## What It Does

These skills turn the agent into a data analyst collaborator. They help you explore datasets, write optimized SQL, build visualizations, create interactive dashboards, and validate analyses before sharing with stakeholders.

### With a Data Warehouse Server

Connect your data warehouse's MCP server (e.g., Snowflake, Databricks, BigQuery, or any SQL-compatible database) for the best experience. The agent will:

- Query your data warehouse directly
- Explore schemas and table metadata
- Run analyses end-to-end without copy-pasting
- Iterate on queries based on results

### Without a Data Warehouse Server

Without a data warehouse server, paste SQL results or attach CSV/Excel files (or name their paths) for analysis and visualization. The agent can also write SQL queries for you to run manually, and then analyze the results you provide.

## Commands

| Command | Description |
|---------|-------------|
| `/knowledge-work:data-analyze` | Answer data questions -- from quick lookups to full analyses |
| `/knowledge-work:data-explore-data` | Profile and explore a dataset to understand its shape, quality, and patterns |
| `/knowledge-work:data-write-query` | Write optimized SQL for your dialect with best practices |
| `/knowledge-work:data-create-viz` | Create publication-quality visualizations with Python |
| `/knowledge-work:data-build-dashboard` | Build interactive HTML dashboards with filters and charts |
| `/knowledge-work:data-validate-data` | QA an analysis before sharing -- methodology, accuracy, and bias checks |

## Skills

| Skill | Description |
|-------|-------------|
| `knowledge-work/data/sql-queries` | SQL best practices across dialects, common patterns, and performance optimization |
| `knowledge-work/data/explore-data` | Data profiling, quality assessment, and pattern discovery |
| `knowledge-work/data/data-visualization` | Chart selection, Python viz code patterns, and design principles |
| `knowledge-work/data/statistical-analysis` | Descriptive stats, trend analysis, outlier detection, and hypothesis testing |
| `knowledge-work/data/validate-data` | Pre-delivery QA, sanity checks, and documentation standards |
| `knowledge-work/data/build-dashboard` | HTML/JS dashboard construction with Chart.js, filters, and styling |

## Example Workflows

### Ad-Hoc Analysis

```
You: /knowledge-work:data-analyze What was our monthly revenue trend for the past 12 months, broken down by product line?

Agent: [Writes SQL query] → [Executes against data warehouse] → [Generates trend chart]
       → [Identifies key patterns: "Product line A grew 23% YoY while B was flat"]
       → [Validates results with sanity checks]
```

### Data Exploration

```
You: /knowledge-work:data-explore-data users table

Agent: [Profiles table: 2.3M rows, 47 columns]
       → [Reports: created_at has 0.2% nulls, email has 99.8% cardinality]
       → [Flags: status column has unexpected value "UNKNOWN" in 340 rows]
       → [Suggests: "High-value dimensions to explore: plan_type, signup_source, country"]
```

### Query Writing

```
You: /knowledge-work:data-write-query I need a cohort retention analysis -- users grouped by signup month,
     showing what % are still active 1, 3, 6, and 12 months later. We use Snowflake.

Agent: [Writes optimized Snowflake SQL with CTEs]
       → [Adds comments explaining each step]
       → [Includes performance notes about partition pruning]
```

### Dashboard Building

```
You: /knowledge-work:data-build-dashboard Create a sales dashboard with monthly revenue, top products,
     and regional breakdown. Here's the data: [pastes CSV]

Agent: [Generates self-contained HTML dashboard]
       → [Includes interactive Chart.js visualizations]
       → [Adds dropdown filters for region and time period]
       → [Publishes it as a page for review]
```

### Pre-Share Validation

```
You: /knowledge-work:data-validate-data [shares analysis document]

Agent: [Reviews methodology] → [Checks for survivorship bias in churn analysis]
       → [Verifies aggregation logic] → [Flags: "Denominator excludes trial users
          which could overstate conversion rate by ~5pp"]
       → [Confidence: "Ready to share with noted caveat"]
```

## Connecting Your Data Stack

> For tool categories and examples, see [CONNECTORS.md](CONNECTORS.md). Check which servers are connected as `knowledge-work/caudra/tools.md` describes.

These skills work best when connected to your data infrastructure. Add MCP servers for:

- **Data Warehouse**: Snowflake, Databricks, BigQuery, Definite, or any SQL-compatible database
- **Analytics/BI**: Amplitude, Looker, Tableau, or similar
- **Notebooks**: Jupyter, Hex, or similar
- **Spreadsheets**: Google Sheets, Excel
- **Data Orchestration**: Airflow, dbt, Dagster, Prefect
- **Data Ingestion**: Fivetran, Airbyte, Stitch

Add each server to your MCP config, `~/.config/caudra/mcp.toml` or the project's `.caudra/mcp.toml`, to enable direct data access (`knowledge-work/caudra/tools.md`).
