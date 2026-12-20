<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# Finance & Accounting Skills

These skills support month-end close, journal entry preparation, account reconciliation, financial statement generation, variance analysis, and SOX audit support.

> **Important**: These skills assist with finance and accounting workflows but do not provide financial, tax, or audit advice. All outputs should be reviewed by qualified financial professionals before use in financial reporting, regulatory filings, or audit documentation.

## Installation

Set `knowledge_work = true` under `[plugins.skill]` in `caudra.toml`.

## Commands

| Command | Description |
|---------|-------------|
| `/knowledge-work:finance-journal-entry` | Journal entry preparation — generate accruals, fixed asset entries, prepaids, payroll, and revenue entries with proper debits/credits and supporting detail |
| `/knowledge-work:finance-reconciliation` | Account reconciliation — compare GL balances to subledger, bank, or third-party balances and identify reconciling items |
| `/knowledge-work:finance-financial-statements` | Income statement generation — produce P&L with period-over-period comparison and variance analysis |
| `/knowledge-work:finance-variance-analysis` | Variance/flux analysis — decompose variances into drivers with narrative explanations and waterfall analysis |
| `/knowledge-work:finance-sox-testing` | SOX compliance testing — generate sample selections, testing workpapers, and control assessments |

## Skills

| Skill | Description |
|-------|-------------|
| `knowledge-work/finance/journal-entry-prep` | JE preparation best practices, standard accrual types, supporting documentation requirements, and review workflows |
| `knowledge-work/finance/reconciliation` | Reconciliation methodology for GL-to-subledger, bank recs, and intercompany, with reconciling item categorization and aging |
| `knowledge-work/finance/financial-statements` | Income statement, balance sheet, and cash flow statement formats with GAAP presentation and flux analysis methodology |
| `knowledge-work/finance/variance-analysis` | Variance decomposition techniques (price/volume, rate/mix), materiality thresholds, narrative generation, and waterfall charts |
| `knowledge-work/finance/close-management` | Month-end close checklist, task sequencing, dependencies, status tracking, and common close activities by day |
| `knowledge-work/finance/audit-support` | SOX 404 control testing methodology, sample selection, documentation standards, and deficiency classification |

## Example Workflows

### Month-End Close

1. Run `/knowledge-work:finance-journal-entry ap-accrual 2024-12` to generate AP accrual entries
2. Run `/knowledge-work:finance-journal-entry prepaid 2024-12` to amortize prepaid expenses
3. Run `/knowledge-work:finance-journal-entry fixed-assets 2024-12` to book depreciation
4. Run `/knowledge-work:finance-reconciliation cash 2024-12` to reconcile bank accounts
5. Run `/knowledge-work:finance-reconciliation accounts-receivable 2024-12` to reconcile AR subledger
6. Run `/knowledge-work:finance-financial-statements monthly 2024-12` to generate the P&L with flux analysis

### Variance Analysis

1. Run `/knowledge-work:finance-variance-analysis revenue 2024-Q4 vs 2024-Q3` to analyze revenue variances
2. Run `/knowledge-work:finance-variance-analysis opex 2024-12 vs budget` to investigate operating expense variances
3. Review the waterfall analysis and provide context on unexplained variances

### SOX Testing

1. Run `/knowledge-work:finance-sox-testing revenue-recognition 2024-Q4` to generate revenue control testing workpapers
2. Run `/knowledge-work:finance-sox-testing procure-to-pay 2024-Q4` to test procurement controls
3. Review sample selections and document test results

## Connected tools

> See [CONNECTORS.md](CONNECTORS.md) for tool categories and `knowledge-work/caudra/tools.md` to check which tools are available.

Connect the financial data sources you use:

### ERP / Accounting System

Connect your ERP (e.g., NetSuite, SAP) to pull trial balances, subledger data, and journal entries automatically.

### Data Warehouse

Connect your data warehouse (e.g., Snowflake, BigQuery) to query financial data, run variance analysis, and pull historical comparisons.

### Spreadsheets

Connect spreadsheet tools (e.g., Google Sheets) for workpaper generation, reconciliation templates, and financial model updates. For `.xlsx` files in the project, the agent uses `sheet` in `code`, with no server to connect.

### Analytics / BI

Connect your BI platform (e.g., Tableau, Looker) to pull dashboards, KPIs, and trend data for variance explanations.

> **Note:** Connect your ERP and data warehouse to pull financial data automatically. Without these, paste data, attach files, or give their paths for analysis.

## Configuration

Add MCP servers for the relevant tools to `~/.config/caudra/mcp.toml` or the project’s `.caudra/mcp.toml`. These are the kinds of tools the finance skills use:

- `erp-accounting` — ERP or accounting system for GL, subledger, and JE data
- `data-warehouse` — Data warehouse for financial queries and historical data
- `spreadsheets` — Spreadsheet tools for workpaper generation
- `analytics-bi` — BI tools for dashboards and KPI data
- `documents` — Document storage for policies, memos, and support
- `email` — Email for sending reports and requesting approvals
- `chat` — Team communication for close status updates and questions
