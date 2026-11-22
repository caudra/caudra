import { expect, test } from "bun:test"

import { contextAttachment, fileMention, textAttachment, type Attachment } from "@/composer/draft"
import { attachmentOrigin, EDIT, inspectLabel, tokensLabel, VIEW } from "@/composer/inspect"

const TEXT = "quoted"
const PDF: Attachment = { id: "pdf", kind: "resource", name: "spec.pdf", size: 3, block: { type: "resource", resource: { uri: "attachment:pdf/spec.pdf", mimeType: "application/pdf", blob: "AAAA" } } }

test.each([
  [contextAttachment({ label: "Reply", text: TEXT, source: { kind: "selection" } }), `${EDIT} Reply`, "Quoted from the conversation"],
  [contextAttachment({ label: "a.ts:3", text: TEXT, source: { kind: "file", uri: "src/a.ts", line: 3 } }), `${EDIT} a.ts:3`, "Selected in src/a.ts"],
  [contextAttachment({ label: "Element", text: TEXT, source: { kind: "browser", uri: "https://example.com/" } }), `${EDIT} Element`, "Picked on https://example.com/"],
  [textAttachment(TEXT), `${EDIT} Pasted text.txt`, "Pasted text"],
  [fileMention("/project", "src/main.rs")!, `${VIEW} src/main.rs`, "File mention"],
  [PDF, `${VIEW} spec.pdf`, "application/pdf"]
])("an attachment's chip and inspector name what it is and where it came from", (attachment, label, origin) => {
  expect(inspectLabel(attachment)).toBe(label)
  expect(attachmentOrigin(attachment)).toBe(origin)
})

test.each([
  [1, "~1 token"],
  [340, "~340 tokens"],
  [2_134, "~2.1k tokens"]
])("an estimate of %d reads as the agent words it", (tokens, label) => {
  expect(tokensLabel(tokens)).toBe(label)
})
