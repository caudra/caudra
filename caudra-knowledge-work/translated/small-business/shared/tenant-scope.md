<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# Tenant scope — a connected document store is not the owner's by default

**Shared across every small-business skill.** The failure this prevents: `knowledge-work/small-business/grant-rfp-writer`
has no MCP server for an opportunity feed, falls back to Google Drive,
and the Drive connected to the session belongs to a different
company. The skill reads another tenant's confidential project notes and
treats them as the owner's past performance. Nothing in the server says
whose Drive it is.

## The rules

1. **A document store (Google Drive, M365, Notion, Dropbox) is an input for
   the owner's own files only.** Before the first read, confirm it is theirs:
   the connected account's email domain or display name matches the
   `## Business context` block (business name, website domain), or the
   owner has named the folder or file in this session. If there is no
   business context yet, or the account does not match, stop and ask in one
   line — "The Drive connected here looks like <account>; is that yours, or
   should I work from a file you give me?" — and read nothing until the answer.
2. **Search by name, never browse.** Every document-store query carries the
   business name, the program or project name, or the exact file name the
   owner gave. "Recent files" and unscoped folder listings are never a
   discovery path.
3. **A missing data server never falls back to a document store.** No
   opportunity feed, no CRM, no ledger means web research where a public
   source exists, a file the owner attaches or names, or a question to the owner. It never means
   "look in Drive for something similar."
4. **Anything that came from a mismatched store is discarded, not
   summarised.** If a read already happened before the mismatch was noticed,
   say so, drop it from the working set, and do not carry any of it into a
   deliverable.

## Skills this governs first

`knowledge-work/small-business/grant-rfp-writer` (past submissions from Drive or M365). The same four
rules are linked at the first read in `knowledge-work/small-business/proposal-builder`, `knowledge-work/small-business/contract-review`,
`knowledge-work/small-business/job-post-builder`, `knowledge-work/small-business/hiring-screener`, `knowledge-work/small-business/inbox-manager`, `knowledge-work/small-business/speed-to-lead`,
`knowledge-work/small-business/outreach-composer`, and `knowledge-work/small-business/invoice-chase`. A mailbox is a document store for
this purpose: a connected Gmail or Microsoft 365 is the owner's only once its
address matches the business context or the owner names it.
