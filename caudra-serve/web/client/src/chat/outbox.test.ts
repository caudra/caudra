import { expect, test } from "bun:test"
import type { ContentBlock } from "@agentclientprotocol/sdk"

import { OUTBOX_BYTES, OUTBOX_FULL, outboxRefusal, outboxText, readOutbox, type OutboxEntry } from "@/chat/outbox"
import { promptBlocks, type Draft } from "@/composer/draft"
import { pasteLabel, type Paste } from "@/composer/pastes"

const TEXT = "Fix the build."
const PASTE: Paste = { id: 1, text: "error one\nerror two\nerror three" }
const IMAGE: ContentBlock = { type: "image", mimeType: "image/png", data: "aGVsbG8=" }

function entry(messageId: string, content: ContentBlock[]): OutboxEntry {
  return { sessionId: "s1", promptId: `p-${messageId}`, messageId, text: TEXT, content, draft: { text: TEXT, attachments: [] }, createdAt: 1, sentOn: 3 }
}

function imageOf(bytes: number): ContentBlock {
  return { type: "image", mimeType: "image/png", data: "a".repeat(bytes) }
}

test("images count toward the outbox's cap, and a prompt past it is refused", () => {
  const half = OUTBOX_BYTES / 2
  const held = [entry("m1", [imageOf(half)])]

  expect(outboxRefusal(held, [imageOf(half / 2)])).toBeNull()
  expect(outboxRefusal(held, [imageOf(half)])).toBe(OUTBOX_FULL)
})

test("the file keeps each prompt and its message id, waiting again", () => {
  const kept = readOutbox(outboxText([entry("m1", [{ type: "text", text: TEXT }, IMAGE])]))

  expect(kept).toHaveLength(1)
  expect(kept[0]).toMatchObject({ messageId: "m1", promptId: "p-m1", content: [{ type: "text", text: TEXT }, IMAGE], sentOn: null })
  expect(kept[0]!.draft.text).toBe(TEXT)
  expect(kept[0]!.draft.attachments).toHaveLength(1)
})

test("a prompt with a folded paste comes back from the file with its chip", () => {
  const chipped: Draft = { text: `${TEXT} ${pasteLabel(PASTE)}`, attachments: [], pastes: [PASTE] }
  const [kept] = readOutbox(outboxText([entry("m1", promptBlocks(chipped))]))

  expect(kept!.draft).toEqual(chipped)
})

test("a prompt out when the file was written comes back as one that may have gone out, and one never sent does not", () => {
  const kept = readOutbox(outboxText([entry("m1", [{ type: "text", text: TEXT }]), { ...entry("m2", [{ type: "text", text: TEXT }]), sentOn: null }]))

  expect(kept.map((held) => [held.messageId, held.sentOn, held.uncertain])).toEqual([
    ["m1", null, true],
    ["m2", null, undefined],
  ])
})

test.each([
  ["nothing", null],
  ["text that is not JSON", "{"],
  ["another version", JSON.stringify({ version: 99, prompts: [] })],
])("a file holding %s gives no prompts", (_, text) => {
  expect(readOutbox(text)).toEqual([])
})
