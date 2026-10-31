import { expect, test } from "bun:test"

import {
  ATTACHMENTS_TOO_LARGE,
  IMAGE_TOO_LARGE,
  LARGE_PASTE_BYTES,
  MAX_ATTACHMENTS,
  MAX_IMAGE_BYTES,
  MAX_PROMPT_WIRE_BYTES,
  MAX_TEXT_BYTES,
  TEXT_TOO_LARGE,
  PROMPT_TOO_LARGE,
  UNSUPPORTED_IMAGE,
  byteLength,
  draftRefusal,
  hasPrompt,
  imageRefusal,
  largePaste,
  promptBlocks,
  textAttachment,
  type Attachment,
} from "@/composer/draft"
import { readCatalog } from "@/composer/catalog"
import { commandSuggestions, complete, fileProvider, triggerAt } from "@/composer/suggestions"
import { Refused } from "@/lib/api"

const IMAGE: Attachment = {
  id: "image",
  kind: "image",
  name: "sample.png",
  size: 3,
  mimeType: "image/png",
  data: "YWJj",
}
const TEXT = "Keep this text intact."
const COMMAND = { name: "skill", description: "Load a skill", input: { hint: "optional instructions" } }

test.each([
  ["/", 1, "command", ""],
  ["/ski", 4, "command", "ski"],
  [" @src/main.rs", 13, "mention", "src/main.rs"],
  ["see @src/main.rs", 8, "mention", "src"],
  ["user@host", 9, null, ""],
  ["read /tmp/file", 14, null, ""],
  ["/tmp/file", 9, null, ""],
  ["/skill instructions", 19, null, ""],
  ["@path next", 10, null, ""],
] as const)("trigger in %s at %i", (text, cursor, kind, query) => {
  const trigger = triggerAt(text, cursor)
  expect(trigger?.kind ?? null).toBe(kind)
  if (kind) expect(trigger?.query).toBe(query)
})

test("completion replaces the whole token even when the cursor is in its middle", () => {
  const text = "see @src/main.rs next"
  const result = complete(text, triggerAt(text, 8)!, "@src/lib.rs")
  expect(result.text).toBe("see @src/lib.rs  next")
  expect(result.cursor).toBe(16)
  expect(commandSuggestions([COMMAND], "ski")[0].detail).toContain(COMMAND.input.hint)
})

test.each([LARGE_PASTE_BYTES - 1, LARGE_PASTE_BYTES, LARGE_PASTE_BYTES + 1])(
  "large paste uses UTF-8 bytes at %i",
  (size) => {
    expect(largePaste("a".repeat(size))).toBe(size >= LARGE_PASTE_BYTES)
  }
)

test("multibyte text becomes an attachment at the byte threshold", () => {
  const text = "é".repeat(LARGE_PASTE_BYTES / 2)
  expect(largePaste(text)).toBe(true)
  expect(textAttachment(text).size).toBe(byteLength(text))
})

test.each([
  ["image/png", MAX_IMAGE_BYTES, null],
  ["image/jpeg", MAX_IMAGE_BYTES + 1, IMAGE_TOO_LARGE],
  ["image/heic", 1, UNSUPPORTED_IMAGE],
  ["image/svg+xml", 1, UNSUPPORTED_IMAGE],
  ["text/plain", 1, UNSUPPORTED_IMAGE],
])("image rules for %s of %i bytes", (type, size, refusal) => {
  expect(imageRefusal({ type: type as string, size: size as number })).toBe(refusal)
})

test("attachments send image bytes and embedded text, not their chip labels", () => {
  const attachment = textAttachment(TEXT)
  const blocks = promptBlocks({ text: "Inspect these", attachments: [IMAGE, attachment] })
  expect(blocks).toEqual([
    { type: "text", text: "Inspect these" },
    { type: "image", data: IMAGE.data, mimeType: IMAGE.mimeType },
    {
      type: "resource",
      resource: { uri: `attachment:${attachment.id}/Pasted%20text.txt`, mimeType: "text/plain", text: TEXT },
    },
  ])
  expect(hasPrompt({ text: "", attachments: [IMAGE] })).toBe(true)
  expect(hasPrompt({ text: " \n", attachments: [] })).toBe(false)
})

test("aggregate image and text limits reject oversized messages", () => {
  expect(draftRefusal({ text: "", attachments: [{ ...IMAGE, size: MAX_IMAGE_BYTES }, IMAGE] })).toBe(
    ATTACHMENTS_TOO_LARGE
  )
  expect(draftRefusal({ text: "", attachments: Array(MAX_ATTACHMENTS + 1).fill(IMAGE) })).toBe(
    ATTACHMENTS_TOO_LARGE
  )
  expect(draftRefusal({ text: "x".repeat(MAX_TEXT_BYTES), attachments: [textAttachment(TEXT)] })).toBe(
    TEXT_TOO_LARGE
  )
})

test("wire size includes base64 and JSON escapes before a prompt is sent", () => {
  const image = {
    ...IMAGE,
    size: MAX_IMAGE_BYTES - MAX_TEXT_BYTES,
    data: "A".repeat(Math.ceil((MAX_IMAGE_BYTES - MAX_TEXT_BYTES) / 3) * 4),
  }
  const escaped = { text: "\u0000".repeat(MAX_TEXT_BYTES), attachments: [image] }
  expect(byteLength(JSON.stringify(promptBlocks(escaped)))).toBeGreaterThan(MAX_PROMPT_WIRE_BYTES)
  expect(draftRefusal(escaped)).toBe(PROMPT_TOO_LARGE)
})

test("file suggestions use the authenticated quick-open interface and preserve ranking", async () => {
  const requests: string[] = []
  const provider = fileProvider(async (path) => {
    requests.push(path)
    return Response.json(["src/lib.ts", "../secret", "/outside", "src/main.ts"])
  })
  expect(await provider("tree id", "src/", new AbortController().signal)).toEqual([
    "src/lib.ts",
    "src/main.ts",
  ])
  expect(requests).toEqual(["/api/worktrees/tree%20id/quick-open?q=src%2F"])
})

test("only a missing file endpoint falls back to no results", async () => {
  const missing = fileProvider(async () => {
    throw new Refused("Not found", 404)
  })
  expect(await missing("tree", "", new AbortController().signal)).toEqual([])
  const refused = fileProvider(async () => {
    throw new Refused("Forbidden", 403)
  })
  await expect(refused("tree", "", new AbortController().signal)).rejects.toThrow("Forbidden")
})

test("model catalog accepts the server shape and rejects malformed entries", () => {
  const catalog = {
    defaultModel: "p/m",
    models: [{ id: "p/m", name: "m", provider: "p", contextWindow: 128000, efforts: ["high"], fast: false }],
  }
  expect(readCatalog(catalog)).toEqual(catalog)
  expect(readCatalog({ models: [{ id: "p/m" }] })).toBeNull()
})
