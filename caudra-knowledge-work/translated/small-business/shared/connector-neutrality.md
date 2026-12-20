<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# Vendor neutrality — a rule for every small-business skill

Scope: **every skill, command, reference file, and onboarding flow.** This is
Anthropic's positioning for these skills, not a house preference: the owner's
tool set decides what gets called. The skills never decide which vendor an
owner should have.

---

## The rule

**MCP servers in the same category are peers.** A ledger is a ledger. A CRM is
a CRM. A mailbox is a mailbox. No skill names one of them as the default, the
primary, the one that takes precedence, the fallback vendor, the alternate,
or the lesser path. Name what is connected, and run on that.

Categories this applies to, and the products in each that the skills cover today
(alphabetical, which is the order every list in these skills uses when more than
one is named):

| Category | Products |
|---|---|
| Accounting ledger | MYOB, NetSuite, QuickBooks, Xero, Zoho Books |
| CRM | HubSpot, Monday.com, Salesforce, Zoho CRM |
| Lead data and enrichment | Apollo, Clay |
| Mail | Gmail, Microsoft 365 |
| Calendar | Google Calendar |
| Payroll | Gusto, QuickBooks Payroll |
| Payments | PayPal, Square, Stripe |
| Storefront and point of sale (holds orders and stock) | Shopify, Square |
| Files | Google Drive, Microsoft 365 |
| Support | Zoho Desk |

Each is an MCP server the owner adds to their MCP config
(`knowledge-work/caudra/tools.md`). Salesforce's server (Headless 360) has a
per-org address and OAuth client, so the owner adds it with their own org's
values; once added it is a peer like the rest. A tool that is not on this table
is reached through `knowledge-work/small-business/build-connector`, which looks
for an existing MCP server for the tool first and connects through Zapier's MCP
server otherwise. Once connected, it joins its category as a peer.

---

## What "peers" means in practice

**Gating is by category, never by vendor.** A skill that needs a ledger says
"a ledger (MYOB, NetSuite, QuickBooks, Xero, or Zoho Books)," and any one of
them opens the gate. The router's map of servers is written the same way.

**Two connected in one category: read both, total from one.** Each server
supplies what it uniquely holds. Any figure that must come from a single
place — a cash balance, a revenue total, an AR figure — comes from the one
the owner names as the source of record for that run, and the output says
which. Never sum the same figure across two servers: that double-counts.
The router's Step 5 multiple-choice is how the owner names it; the answer
sticks for the session and can be stored in the business context.

**Capability limits are stated as capabilities, not as judgments.** "This
server has no bill-write path, so the entries are exported for keying in"
is a capability. "Xero is read-only here, better if QuickBooks is
mid-migration" is a ranking. Write the first kind. Where a server genuinely
cannot do part of a skill (MYOB holds no cash balance; a read-only ledger
cannot post a journal; Zoho Books holds no bill object, no bank feed, and no
report endpoints), say what it cannot do and what the skill does instead, in
one line, without comparing it to another vendor.

**Metered servers say the price before spending.** A lead-data server
charges credits per enriched row. A skill that uses one names the row count
and asks once per run before enriching. That is an approval gate, not a
ranking.

**Vendor-specific technical notes are fine.** A file like
`shared/quickbooks-report-traps.md` documents real behaviour of one
server. That is not a preference; it is a gotcha. Keep those, label them
as specific to that server, and add sibling files for other servers as their
traps are found.

**Worked examples may name a vendor.** An example has to run on something.
Naming QuickBooks in a transcript is fine; saying "let's connect QuickBooks
first" as advice is not. Examples show the owner's tool being used, never
being chosen for them.

---

## One product, two entries

The owner's MCP config can hold the same product twice: once in the global
`~/.config/caudra/mcp.toml` and once in the project's `.caudra/mcp.toml`, under
two names, or once directly and once through Zapier's MCP server. Each entry is
its own namespace in the `code` tool, and one can be connected while the other
reads `needs login`. For example, an owner can see both `trello` (connected)
and `trello_work` (needs login). Same product, two entries.

**Identity is the product, not the entry.** Two entries for one product are
one tool. Rules, in order:

1. **Call whichever entry is connected.** If both are, pick one for the whole
   run. Never call both.
2. **Two entries are not two vendors.** The "two connected in one
   category" rule above is for two vendors (two ledgers, two CRMs). Two
   entries for one vendor never trigger the source-of-record question.
3. **An entry that needs login is not "not connected."** When another entry
   for the product is live, the tool is connected, full stop. Do not report
   it missing, do not ask the owner to sign in to the other entry, do not
   send them to `/mcp` for a tool that is already working.
4. **When the only entry needs login,** that is the ordinary "connect it"
   path. Say once that the owner can sign in with `caudra mcp auth <name>`, or
   check its state with `/mcp`.
5. **Owner-facing text names the product.** "Trello," never the entry's
   name. The business-context `Connected tools` line stores product names
   only, so a later skill never inherits an entry name.
6. **Namespaces differ.** Each entry's tools sit under its own namespace in
   `code`. Anything that matches on tool names must match every entry for the
   product.

What this rule cannot do: merge the two entries. That is the owner's config.
Until they remove one, the skills behave correctly with one entry, two, or
two where one needs login.

---

## Onboarding and the router

- **Ask, never recommend.** Onboarding asks what the owner uses for
  bookkeeping, for customers, for mail. It does not propose a vendor. If the
  owner has no tool in a category, the recipe's no-server path runs and
  the category is named ("when you pick a bookkeeping tool, connect it and
  this gets deeper"), without a product name attached.
- **We have it, or we connect it, or we fall back.** In that order, said once,
  with the trade-off in one line. Never pitch a competing tool because ours
  is missing.
- **The router prefers what is connected.** Its Step 5 rules already say so.
  The neutrality rule adds: when nothing in a category is connected, the
  router names the category and the fallback, not a vendor to go and buy.

---

## What this rule does not change

- **Approval gates.** Neutral does not mean permissive. Every write still
  needs its yes.
- **Honesty about scope.** A skill built for one country's tax regime says
  so (`shared/currency-and-locale.md`). That is a scope statement, not a
  vendor ranking.

---

## Words to avoid between same-category servers

default · primary · takes precedence · fallback (as a vendor label) · alternate
· alternative · lesser · backup path · the one most owners use · preferred

Use instead: "whichever is connected," "the connected ledger," "a ledger
(MYOB, NetSuite, QuickBooks, Xero, or Zoho Books)," "the one the owner named
as source of record."
