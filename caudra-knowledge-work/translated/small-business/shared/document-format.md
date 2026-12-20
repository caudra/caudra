<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# Document format preference — default and override for every small-business skill

**Scope:** skills that hand the owner a document meant to leave the
conversation — a proposal, a job post, a hiring packet. This is not about
dashboards, call sheets, or anything read once and acted on inside chat —
`shared/artifact-style.md`'s own delivery rule already covers those, and
this file does not change them.

---

## The preference

Set once during `knowledge-work/small-business/smb-onboard`, stored with the `memory` tool in the note
`business-context.md` as the `Output preference` line of the `## Business context` block (the block
format is in `skills/smb-onboard/reference/onboard-checklist.md`). The six
stored values are `visual artifacts`, `docx`, `md`, `notion`, `canva`, `best
for skill`; the six choices below map onto them in that order:

Six options, asked as multiple choice:

- **A styled page here (an HTML page, `knowledge-work/caudra/output.md`)** — the default, and what most owners
  want most of the time. Easy to view, easy to share a link to, nothing to
  download.
- **Word documents (.docx)** — for owners who print, email as attachments, or
  need to hand-edit in Word before sending.
- **Plain markdown or text files** — for owners pasting content into their
  own tools (a job board, an ATS, a CMS) rather than sending a file as-is.
- **Notion pages** — the document is created as a page through the Notion
  MCP server, in a destination the owner names, never overwriting an existing
  page. If Notion is not connected this run, say so and fall back to the HTML
  page; do not block the deliverable. The write rules are the same ones
  `shared/artifact-style.md` sets for the `notion` preference.
- **Canva Docs** — the document is created as a Canva Doc through the Canva
  MCP server, a new design each run, named with the date, content placed
  verbatim. If Canva is not connected this run, say so and fall back to the
  HTML page; do not block the deliverable. The write rules and the
  content limits (no tables, charts, or links in a Canva Doc) are the ones
  `shared/artifact-style.md` sets for the `canva` preference.
- **Whichever fits the moment** — the owner is fine leaving it to judgment
  call per document. Treat this the same as no preference at all.

## The default

The owner's request for this run takes precedence over a saved preference. Load `typst` for a printable proposal or letter and `slide-decks` for a presentation. See `knowledge-work/caudra/output.md` for source files and PDF delivery.

**No stored preference, or "whichever fits the moment" → HTML page.**
Every skill this file governs defaults to rendering the document as a house-
style page and nothing else, unless the owner's stored preference says
otherwise, or a specific downstream mechanism requires a real file regardless
of preference (below).

## The override — when a real file is required regardless of preference

A stated preference for HTML never removes a file the *mechanism* requires,
it only removes files that existed purely as a courtesy format. Concretely:

- **E-signature routing** (DocuSign) needs an actual document to attach —
  produce it even if the preference is HTML-only, and say so in one line:
  *"This one still needs a real file for DocuSign — making the .docx for
  that, the page is still there to review first."*
- **A destination that only accepts a file** (a job board's upload field, a
  funder portal's submission format) works the same way — the destination's
  requirement wins, stated plainly, once.

This distinction is the whole point of this file: **preference decides the
courtesy copy; a genuine external requirement is never optional.**

## Skills this governs today

- In Step 5 of `knowledge-work/small-business/proposal-builder`, the preference controls the review copy. Keep the editable DOCX and customer PDF for delivery.
- `knowledge-work/small-business/job-post-builder` — the job post and interview guide follow the
  preference (both are typically pasted or read, not filed); the offer
  letter stays a real file by default because Phase 6 routes it to
  DocuSign — the override rule above, not an exception to it.

**Deliberately not touched:** `knowledge-work/small-business/contract-review`'s redline DOCX (a lawyer
markup format the owner explicitly asks for, not a default), `knowledge-work/small-business/report-builder`
/`knowledge-work/small-business/report-pack`'s XLSX (a working data appendix, not a stylistic document
choice), and `knowledge-work/small-business/grant-rfp-writer` (funder portals dictate the submission
format, not the owner). Applying a personal-taste preference to a file a
third party requires in a specific format would be the wrong fix.

## If the preference is unset when a skill runs

Ask once, briefly, the same way any other missing-context gap gets handled:
*"Quick one — want this as a page here, a Word doc, a Notion or Canva page,
or does it depend?"*
Store the answer as the `Output preference` line in the `## Business context`
block (the `memory` note `business-context.md`) so it is never asked again. Do not
block the deliverable on the answer — default to the HTML page for this run
if the owner is mid-task and would rather answer later.
