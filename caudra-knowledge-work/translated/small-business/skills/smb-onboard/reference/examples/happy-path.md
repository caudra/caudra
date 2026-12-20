<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# Happy path: Retail shop owner, first session

## Setup

- **Owner:** Maria, sole operator of a hardware store with 3 part-time employees
- **Session type:** First session ("get me started")
- **MCP servers before start:** None connected

---

## Transcript

**Agent:** Welcome! I'm going to walk you through getting set up — takes about 15 minutes and ends with me knowing enough about your business to be immediately useful. Ready?

**Maria:** Sure.

**Agent:** What are your biggest day-to-day headaches — money stuff, keeping up with customers, scheduling, or something else?

**Maria:** Cash flow. I never know where I stand until the end of the month, and by then it's too late.

**Agent:** That's the most common one. Let's start with your bookkeeping — what do you use?

**Maria:** Xero.

**Agent:** Xero it is. Once it's connected I can pull your cash position anytime you need it. Here's how to authorize the connection…

*[Maria connects Xero — ~3 minutes]*

**Agent:** Xero is live. I can see the business is in Australia, invoicing in AUD, with a 30 June year end — I'll keep that on file. Let me pull your last 30 days of cash flow right now.

*[runs cash-flow-snapshot]*

**Agent:** Here's your snapshot: AUD 4,200 net cash in for the month, but AUD 6,100 in outstanding invoices, mostly from two contractor accounts. Your biggest gap looks like 30-day customers paying at 45. Does that match what you're seeing?

**Maria:** Yes, exactly. I didn't know I could see that so fast.

**Agent:** That's available anytime. Second tool: your email, so I can cross-reference those invoices with the threads when you want to chase a payment. What do you use?

**Maria:** Gmail.

*[Maria connects Gmail — ~2 minutes]*

**Agent:** Good. A few questions so I know your business — one at a time. What's the one-liner for what you do?

**Maria:** Hardware store. Retail and light contractor supply.

**Agent:** How many people work with you, including yourself?

**Maria:** Four total — me and three part-timers.

**Agent:** What are your top three headaches right now?

**Maria:** Cash flow, slow-paying contractors, and scheduling the part-timers around school.

**Agent:** Which tools do you already use day-to-day?

**Maria:** Xero and Gmail, which we just connected. Also Square for in-store payments.

**Agent:** Got it. Last one: how often would you like me to check in — daily, weekly, or only when you ask?

**Maria:** Weekly's good. Monday mornings.

**Agent:** Here's what I'm about to save as your business profile — let me know if anything's off:

```
Business: Hardware store — retail and light contractor supply
Size: 4 people (including owner)
Top headaches: cash flow gaps · slow-paying contractors · scheduling part-timers
Connected tools: Xero, Gmail
Country: AU
Currency: AUD
Financial year end: 30 June
Weekly cadence: weekly check-in every Monday
Onboarded: 2026-04-23
```

Look right?

**Maria:** Yep, that's it.

**Agent:** Saved. Every skill from here will know your business. Each Monday, just say "weekly check-in" and I'll pull your cash snapshot, flag urgent invoices, and remind you what's due that week. Want to try the invoice reminder skill right now? Say "invoice chase."

---

## Pass criteria

- [ ] Triggered on "get me started"
- [ ] Asked headache question before naming any tool category
- [ ] Named the category (bookkeeping) and asked what the owner uses — never proposed a vendor
- [ ] Read country, currency, and financial year end from the ledger and said so in one line
- [ ] Ran `knowledge-work/small-business/cash-flow-snapshot` immediately after the ledger connected, before interview
- [ ] Connected second tool (mail, owner's choice) before starting interview
- [ ] Asked the interview questions one at a time
- [ ] Showed profile draft before writing, with the three locale fields filled
- [ ] Saved the profile as the `memory` note `business-context.md`
- [ ] Named the weekly cadence trigger phrase explicitly
- [ ] Offered a next skill naturally at the end

---

# Branch B: Owner uses an unsupported tool

## Setup

- **Owner:** Dev, freelance design studio (2 people)
- **Session type:** First session
- **Primary headache:** Customer follow-up
- **Current CRM:** Pipedrive (no MCP server set up)

## Transcript

**Agent:** What are your biggest day-to-day headaches — money stuff, keeping up with customers, scheduling, or something else?

**Dev:** Customer follow-up. Leads slip through.

**Agent:** For customer follow-up, the two pieces I'd want are a CRM and your inbox. What do you use for a CRM?

**Dev:** Pipedrive.

**Agent:** Got it — there's no Pipedrive connection set up yet. Two ways to go: I can connect Pipedrive through Zapier, about ten minutes of setup, and then lead scoring and drafted follow-ups work from inside it. Or you export your leads as a CSV whenever you want a call list and I work from that. Which do you prefer?

**Dev:** CSV for now. I'll think about the connection.

**Agent:** No problem — say "connect Pipedrive" whenever you want it. Next, your inbox, so I can surface customer threads waiting on a reply and draft replies for you. What do you use for email?

**Dev:** Gmail.

*[Dev connects Gmail — ~2 minutes]*

**Agent:** Gmail is live. Let me pull the three oldest unread customer threads…

## Pass criteria

- [ ] Named the function ("a CRM and your inbox"), not the platform
- [ ] Asked what the owner uses; never named a CRM vendor unprompted
- [ ] On unsupported tool, offered the Zapier connection and the CSV fallback with one-line trade-offs, no pitch for a competing tool
- [ ] Accepted the owner's decision and moved to the next category
- [ ] No paragraph-long descriptions of any product

---

# Branch C: Owner's tool has no MCP server of its own, connects through Zapier

## Setup

- **Owner:** Priya, owns a two-truck HVAC repair company
- **Session type:** First session
- **Primary headache:** Scheduling overload
- **Current field-service tool:** ServiceTrade (no MCP server of its own)

## Transcript

**Agent:** What are your biggest day-to-day headaches — money stuff, keeping up with customers, scheduling, or something else?

**Priya:** Scheduling. I can never tell what jobs are open until I'm already at the shop.

**Agent:** For that I'd usually want your calendar and your field-service tool. Are you on a system I'd recognize?

**Priya:** ServiceTrade.

**Agent:** There's no ServiceTrade connection built in, but it's on Zapier — I can connect it so your open work orders show up in your morning brief. About twenty minutes on your side. Want to do that now, or start with Google Calendar and add ServiceTrade later?

**Priya:** Let's just do ServiceTrade, that's the whole point of asking for help.

**Agent:** Good — setting up the ServiceTrade connection now.

*[the agent loads knowledge-work/small-business/build-connector, which finds no MCP server of ServiceTrade's own, finds ServiceTrade on Zapier with work-order actions, and sends Priya the link to connect it — she clicks it and signs in on Zapier's page — ~15 minutes]*

**Agent:** ServiceTrade is connected. Let me pull your open work orders right now.

*[runs business-pulse]*

**Agent:** Twelve open work orders, three unassigned. Want those flagged every morning?

**Priya:** Yes, exactly what I needed.

**Agent:** Second tool: let's connect Google Calendar too, so I can see your crew's schedule alongside the work orders.

*[Priya connects Google Calendar — ~2 minutes]*

**Agent:** Good, both are live. I'll come back to the rest of the setup questions in a moment — for now, want me to keep watching for unassigned work orders each morning?

## Pass criteria

- [ ] Named the function ("your field-service tool"), not a guess at the platform
- [ ] Looked for an MCP server of the tool's own before offering Zapier, per Step 2 of `knowledge-work/small-business/build-connector`
- [ ] Named the setup time honestly ("twenty minutes") before starting
- [ ] Ran `knowledge-work/small-business/build-connector` only after the owner chose it, never by default
- [ ] Proved value immediately — pulled real work orders right after the connection completed
- [ ] Did not stall the second tool (Calendar) waiting on the connection to feel "finished"
