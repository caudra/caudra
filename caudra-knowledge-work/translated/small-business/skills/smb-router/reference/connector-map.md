<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# MCP server map

Required and optional MCP servers per skill, plus each skill's fallback with no server. The router uses this to avoid recommending something that will partially fail, and to offer the fallback path instead.

**The lists below are the tested paths, not a wall.** When the owner wants a skill to use a tool that is not listed for it, route to `knowledge-work/small-business/build-connector` first — it looks for an existing MCP server for the tool, then connects through Zapier's MCP server. Once the connection exists, the tool joins that skill like any other optional server, with the same approval gates.

Every skill works with no MCP server connected. "Required" below means required for the *connected* path — the fallback column is always available.

**Call shapes.** Parameter shapes that servers require and tool descriptions do not make obvious are collected in [`../../../shared/connector-call-shapes.md`](../../../shared/connector-call-shapes.md); a skill reads the row for a server before its first call to it.

**Gates are categories, not vendors.** Where a row says "a ledger," any of MYOB, NetSuite, QuickBooks, Xero, or Zoho Books opens the gate; "a payments server" is any of PayPal, Square, or Stripe; "a CRM" is any of HubSpot, Monday.com, Salesforce, or Zoho CRM; "a storefront" is either of Shopify or Square (the servers that hold orders and stock); "Mail" is either of Gmail or Microsoft 365; "a file store" is either of Google Drive or Microsoft 365 (Microsoft 365 is one server covering both of those categories); and none ranks above another (`../../../shared/connector-neutrality.md`). Vendor lists are alphabetical. Capability limits that matter to a gate are in the footnotes under each table, stated as what the server holds, not as a ranking.

---

## Run the business

| Skill | Required | Optional | Fallback with no server |
|---|---|---|---|
| `knowledge-work/small-business/report-builder` | any one data source | Expensify, HubSpot, MYOB, NetSuite, PayPal, QuickBooks, Ramp, Shopify, Square, Stripe, Xero, Zoho Books | CSV/XLSX file — fully functional |
| `knowledge-work/small-business/business-pulse` | none | Calendar, DocuSign, Expensify, Gmail or M365, Gusto, HubSpot, MYOB, NetSuite, PayPal, QuickBooks, Ramp, RingEx Chat, Shopify, Slack, Stripe, TikTok Ads, Xero, Zoho Books, Zoho Desk | builds from whatever exists, or pasted data |
| `knowledge-work/small-business/cash-flow-snapshot` | a ledger (MYOB, NetSuite, QuickBooks, Xero, or Zoho Books) or a payments server (PayPal, Square, or Stripe) | Gusto, Ramp, Shopify | CSV file |
| `knowledge-work/small-business/month-end-prep` | a ledger (MYOB, NetSuite, QuickBooks, Xero, or Zoho Books) | Expensify, Gusto, PayPal, Ramp, Shopify, Square, Stripe | statement/CSV files |
| `knowledge-work/small-business/invoice-chase` | a ledger (MYOB, NetSuite, QuickBooks, Xero, or Zoho Books) | Airwallex, Gmail, Microsoft 365, PayPal, Shopify, Square, Stripe | AR CSV in, drafted reminders out |
| `knowledge-work/small-business/ap-processor` | a ledger (MYOB, NetSuite, QuickBooks, Xero, or Zoho Books) + Mail (Gmail or M365) | Expensify, Ramp | PDF/photo bill files, entries exported |
| `knowledge-work/small-business/payroll-prep` | Gusto or QuickBooks Payroll | a ledger with a write path, for the journal post | timesheet file → validated run sheet |
| `knowledge-work/small-business/inventory-planner` | Shopify or Square | Calendar, NetSuite, QuickBooks | sales + stock CSV |
| `knowledge-work/small-business/inbox-manager` | Gmail or M365 | Slack | pasted/forwarded email text |
| `knowledge-work/small-business/hiring-screener` | Mail (Gmail or M365) + Calendar | DocuSign, Drive or M365, Gusto, Trello | resume files, drafts for manual send |
| `knowledge-work/small-business/job-post-builder` | none | DocuSign, Drive or M365 | fully standalone |
| `knowledge-work/small-business/contract-review` | none (a file) | DocuSign, Drive or M365, Gmail or M365 | a file is the primary mode |
| `knowledge-work/small-business/tax-season-organizer` | a ledger (MYOB, NetSuite, QuickBooks, Xero, or Zoho Books) | Expensify, Gusto, PayPal, Ramp, Square, Stripe | CSV/document files; the tax math is US-only (`../../../shared/currency-and-locale.md`) |
| `knowledge-work/small-business/ticket-deflector` | a payments server (PayPal, Square, or Stripe), a CRM, or Mail | Atlassian, RingEx Chat, Shopify, Zoho Desk | pasted text |

Ledger capability notes (what each holds, per its own reference files):
- **MYOB** — P&L, AR and AP balances, sales totals, payment terms. No bank or cash balances, no vendor or payee detail, no customer email addresses. A skill that needs those asks the owner or uses another source, and says so.
- **Xero** — P&L, bank transactions, bills, invoices, aged receivables, organisation record. Bill and invoice attachments are visible. See `../../month-end-prep/reference/xero-reconcile.md`.
- **NetSuite** — full ledger via reports and SuiteQL. Common at the larger end of the segment.
- **QuickBooks** — full ledger, with the report traps in `../../../shared/quickbooks-report-traps.md`.
- **Zoho Books** — invoices, estimates, sales orders, expenses, purchase orders, customer payments, bank and cash account balances, contacts with a 1099 flag, organisation record. No bill object, no bank-transaction feed, no journals, no report endpoints (P&L, cash flow, aging). A skill that needs those asks for the export and says so; see `../../month-end-prep/reference/zoho-books-reconcile.md`.
- Two ledgers connected: read both, one named as the source of record for totals, never summed.

Storefront and point-of-sale capability notes (what each holds, per its own reference files; the category is defined in `../../../shared/connector-neutrality.md`):
- **Shopify** — orders, customers, products with images, stock levels, and ShopifyQL analytics; shop record carries country and currency. No payouts: the server's scopes exclude Shopify Payments, so settlement timing is asked of the owner, never inferred (`../../cash-flow-snapshot/reference/v2_sources.md`). One `productId` per inventory read (`../../../shared/connector-call-shapes.md`).
- **Square** — orders with line items, catalog with images, inventory counts, payments, and payouts; merchant record carries country and currency. Payments list one location per call, so skills iterate locations. Payouts can be structurally absent on a production account.
- A storefront alone satisfies any gate written as "a CRM, a payments server, or a storefront": order history is who bought what and when.
- Storefront and payments servers both connected: an order and its settlement are one sale. Revenue comes from the one the owner names as source of record; the other supplies timing, fees, or stock.

## Grow the business

| Skill | Required | Optional | Fallback with no server |
|---|---|---|---|
| `knowledge-work/small-business/lead-finder` | Apollo or Clay | HubSpot | web research + customer CSV |
| `knowledge-work/small-business/outreach-composer` | Gmail or M365 | Apollo, Clay, HubSpot, Mailchimp | draft-only, paste anywhere |
| `knowledge-work/small-business/speed-to-lead` | HubSpot + Mail (Gmail or M365) | Calendar, RingEx Chat | forwarded/pasted inquiries |
| `knowledge-work/small-business/lead-triage` | HubSpot | Apollo, Calendar, Clay, Gmail or M365 | pasted/attached lead list |
| `knowledge-work/small-business/proposal-builder` | Drive or M365 | Apollo, Atlassian, Canva, DocuSign, Notion, Trello, Zoom; a ledger or a payments server for pricing history and the deposit invoice | files in, DOCX/PDF out |
| `knowledge-work/small-business/crm-autopilot` | a CRM (HubSpot, Monday.com, Salesforce, or Zoho CRM) | Calendar, Notion, RingEx Chat, Trello, Zoom | built-in spreadsheet CRM |
| `knowledge-work/small-business/growth-pulse` | HubSpot + one revenue source | Mailchimp, PayPal, Shopify, Square, Stripe, TikTok Ads | CSV exports |
| `knowledge-work/small-business/content-strategy` | QuickBooks or PayPal | Shopify, Square | sales CSV |
| `knowledge-work/small-business/social-content-engine` | Canva | HubSpot, Mailchimp, Notion, Shopify, Trello | calendar + copy + briefs for manual posting |
| `knowledge-work/small-business/canva-creator` | Canva, HubSpot | Shopify, Square — product photos and prices read from the store before the owner is asked for them | brief in; calendar, copy, and asset briefs out for manual design and posting |
| `knowledge-work/small-business/review-reputation` | a CRM, a payments server (PayPal, Square, or Stripe), or a storefront (Shopify or Square) | Gmail or M365, Zoho Desk | pasted/exported reviews + web |
| `knowledge-work/small-business/ad-manager` | TikTok Ads (native); other ad platforms through a Zapier connection that `knowledge-work/small-business/build-connector` sets up | Canva | CSV performance exports — the common path today |
| `knowledge-work/small-business/seo-ai-visibility` | none (web-native) | Shopify, Wix | crawls any public site |
| `knowledge-work/small-business/grant-rfp-writer` | Drive or M365 | DocuSign, Calendar, Trello | document files + `websearch` |

## Build & meta

| Skill | Required | Optional | Fallback |
|---|---|---|---|
| `knowledge-work/small-business/build-agent` | none | whatever it builds against | native |
| `knowledge-work/small-business/build-connector` | none | Emergent, Zapier | it builds the fallback |
| `knowledge-work/small-business/smb-onboard` | none | all | interview-based, recommends what to connect |
| `knowledge-work/small-business/brand-style` | none | website via `webfetch` | plain-words brand description; house default on skip |

## Chain skills (11 + 1 in-skill chain)

The eleven chain skills are listed below. The twelfth flow is the scheduled inquiry chain that lives inside the `knowledge-work/small-business/speed-to-lead` skill rather than in a skill of its own, and its gate matches `knowledge-work/small-business/speed-to-lead` (HubSpot + Gmail).

Chains inherit the requirements of the skills they chain. The lead skill's requirement decides whether the chain can start; optional legs degrade per skill.

| Chain | Gate to start |
|---|---|
| `knowledge-work/small-business/report-pack` | any one data server, or CSV |
| `knowledge-work/small-business/pay-the-bills` | a ledger (MYOB, NetSuite, QuickBooks, Xero, or Zoho Books) + Mail (Gmail or M365) |
| `knowledge-work/small-business/restock` | Shopify, Square, or CSV |
| `knowledge-work/small-business/grow-pipeline` | Apollo or Clay, + HubSpot |
| `knowledge-work/small-business/marketing-monday` | any one of PayPal / Shopify / HubSpot; TikTok Ads adds the paid-spend layer |
| `knowledge-work/small-business/reactivate` | a CRM, a payments server (PayPal, Square, or Stripe), or a storefront (Shopify or Square); a ledger and a support desk add invoice and service history |
| `knowledge-work/small-business/plan-payroll` | a ledger (MYOB, NetSuite, QuickBooks, Xero, or Zoho Books); Gusto or QuickBooks Payroll for the timesheet leg |
| `knowledge-work/small-business/close-month` | a ledger (MYOB, NetSuite, QuickBooks, Xero, or Zoho Books) |
| `knowledge-work/small-business/tax-prep` | a ledger (MYOB, NetSuite, QuickBooks, Xero, or Zoho Books); the tax math runs only for a US business |
| `knowledge-work/small-business/monday-brief` | none — degrades gracefully |
| `knowledge-work/small-business/call-list` | HubSpot; Mail (Gmail or M365) adds email context, Google Calendar adds the blocks, Apollo or Clay adds company fit (metered, asked once) |
