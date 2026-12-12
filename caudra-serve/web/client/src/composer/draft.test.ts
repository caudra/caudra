import { expect, test } from "bun:test"
import type { ContentBlock } from "@agentclientprotocol/sdk"

import {
  ATTACHMENTS_TOO_LARGE,
  CONTEXTS_TOO_LARGE,
  CONTEXT_TOO_LARGE,
  IMAGE_TOO_LARGE,
  LARGE_PASTE_BYTES,
  MAX_ATTACHMENTS,
  MAX_CONTEXT_BYTES,
  MAX_CONTEXT_TOTAL_BYTES,
  MAX_IMAGE_BYTES,
  MAX_PROMPT_WIRE_BYTES,
  MAX_TEXT_BYTES,
  TEXT_TOO_LARGE,
  PROMPT_TOO_LARGE,
  UNSUPPORTED_IMAGE,
  byteLength,
  contextAttachment,
  draftRefusal,
  hasPrompt,
  imageRefusal,
  largePaste,
  promptBlocks,
  fileMention,
  worktreeFileMention,
  draftFromBlocks,
  readAttachment,
  MAX_PDF_BYTES,
  PDF_TOO_LARGE,
  textAttachment,
  marksText,
  promptLabel,
  unquoted,
  EMPTY_DRAFT,
  joinedDrafts,
  withoutDraft,
  attachmentText,
  fileUriPath,
  sentHeading,
  withText,
  type Attachment,
  type Draft,
  type ImageAttachment
} from "@/composer/draft"
import { readCatalog, modelGroups } from "@/composer/catalog"
import { chipRanges, expandedText, pasteLabel, type Paste } from "@/composer/pastes"
import {
  NEWER_SERVER,
  PDF_FEATURE,
  RETRY_FEATURE,
  messageId,
  serverFeatures
} from "@/acp/composer"
import {
  commandSuggestions,
  complete,
  fileProvider,
  tokenRanges,
  triggerAt,
  type KnownTokens
} from "@/composer/suggestions"
import { modelDetail } from "@/controls/model"
import { Refused } from "@/lib/api"
import { MESSAGE_ID } from "@/test/ids"

const IMAGE: ImageAttachment = {
  id: "image",
  kind: "image",
  name: "sample.png",
  size: 3,
  mimeType: "image/png",
  data: "YWJj"
}
const TEXT = "Keep this text intact."
const COMMAND = { name: "skill", description: "Load a skill", input: { hint: "optional instructions" } }
const QUOTE = "Quoted reply text."
const KNOWN: KnownTokens = {
  commands: new Set(["compact", "review"]),
  sessions: new Set(["s1"]),
  files: new Set(["src/main.rs", "docs/a b.md"])
}

test.each([
  ["/", 1, "command", ""],
  ["/ski", 4, "command", "ski"],
  [" @src/main.rs", 13, "mention", "src/main.rs"],
  ["see @src/main.rs", 8, "mention", "src"],
  ["user@host", 9, null, ""],
  ["read /tmp/file", 14, null, ""],
  ["/tmp/file", 9, null, ""],
  ["/skill instructions", 19, null, ""],
  ["@path next", 10, null, ""]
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
  ["text/plain", 1, UNSUPPORTED_IMAGE]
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
      resource: { uri: `attachment:${attachment.id}/Pasted%20text.txt`, mimeType: "text/plain", text: TEXT }
    }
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
    data: "A".repeat(Math.ceil((MAX_IMAGE_BYTES - MAX_TEXT_BYTES) / 3) * 4)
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
    "src/main.ts"
  ])
  expect(requests).toEqual(["/api/n/self/worktrees/tree%20id/quick-open?q=src%2F"])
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
    models: [{ id: "p/m", name: "m", provider: "p", contextWindow: 128000, efforts: ["high"], fast: false }]
  }
  expect(readCatalog(catalog)).toEqual(catalog)
  expect(readCatalog({ models: [{ id: "p/m" }] })).toBeNull()
})

test("favourites lead the filtered model picker without duplicate models", () => {
  const model = { id: "p/one", name: "One", provider: "p", contextWindow: 128000, efforts: [], fast: false }
  const favorite = { ...model, id: "p/two", name: "Two", favorite: true }
  const catalog = { defaultModel: model.id, models: [model, favorite] }
  expect(modelGroups(catalog, "")).toEqual([
    { name: "Favorites", models: [favorite] },
    { name: "All models", models: [model] }
  ])
  expect(modelGroups(catalog, "one")).toEqual([{ name: "All models", models: [model] }])
})

test("the model picker finds and names a model by its provider's display name", () => {
  const model = { id: "ninfer-4090/served", name: "served", provider: "ninfer-4090", providerName: "Ninfer 4090", contextWindow: 128000, efforts: [], fast: false }
  const catalog = { defaultModel: model.id, models: [model] }
  expect(modelGroups(catalog, "Ninfer 4090")).toEqual([{ name: "All models", models: [model] }])
  expect(modelDetail(model)).toStartWith("Ninfer 4090 · ")
})

test.each(["../secret", "/outside", "src/../secret", "a\\b", "", "a\0b"])(
  "file mentions refuse unsafe paths",
  (path) => {
    expect(fileMention("/project", path)).toBeNull()
  }
)

test("file mention links encode paths and survive a rewind with image and document blocks", () => {
  const mention = fileMention("/project space", "src/a #?.ts")!
  const blocks = promptBlocks({ text: TEXT, attachments: [IMAGE, mention, textAttachment(TEXT)] })
  expect(blocks[2]).toEqual({
    type: "resource_link",
    name: "src/a #?.ts",
    uri: "file:///project%20space/src/a%20%23%3F.ts"
  })
  expect(promptBlocks(draftFromBlocks(blocks))).toEqual(blocks)
})

test.each([
  ["/repo", "src/a.ts", "src/a.ts", "file:///repo/src/a.ts"],
  ["/repo/web", "web/src/a.ts", "src/a.ts", "file:///repo/web/src/a.ts"],
  ["/repo/web", "website/a.ts", null, null],
  ["/repo/web", "README.md", null, null],
  ["/elsewhere", "src/a.ts", null, null]
])("a worktree file in session folder %s at %s is linked relative to it", (cwd, path, name, uri) => {
  const mention = worktreeFileMention(cwd, "/repo", path)
  if (name === null) expect(mention).toBeNull()
  else expect(mention).toMatchObject({ name, block: { type: "resource_link", name, uri } })
})

test("PDF gates and size limits refuse before reading file bytes", async () => {
  await expect(
    readAttachment(new File(["pdf"], "test.pdf", { type: "application/pdf" }), false)
  ).rejects.toThrow(NEWER_SERVER)
  await expect(
    readAttachment(
      new File([new Uint8Array(MAX_PDF_BYTES + 1)], "test.pdf", { type: "application/pdf" }),
      true
    )
  ).rejects.toThrow(PDF_TOO_LARGE)
  expect(serverFeatures({ protocolVersion: 1, agentCapabilities: {} })).toEqual([])
  expect(
    serverFeatures({
      protocolVersion: 1,
      agentCapabilities: { _meta: { caudra: { features: [RETRY_FEATURE, PDF_FEATURE] } } }
    })
  ).toEqual([RETRY_FEATURE, PDF_FEATURE])
})

test("message ids are msg_ TypeIDs, as the server mints them", () => {
  expect(messageId()).toMatch(MESSAGE_ID)
})

test.each([
  ["/compact now", [["command", 0, 8]]],
  ["/unknown now", []],
  [" /compact", []],
  ["read @src/main.rs please", [["mention", 5, 17]]],
  ["read @src/main.rs:10-20", [["mention", 5, 23]]],
  ["read @src/other.rs", []],
  ['open @"docs/a b.md" now', [["mention", 5, 19]]],
  ['open @"docs/a b.md', []],
  ["user@src/main.rs", []],
  ["ask @session:s1 and @session:s2", [["mention", 4, 15]]],
  ["/review @src/main.rs", [["command", 0, 7], ["mention", 8, 20]]],
  ["مرحبا @src/main.rs", [["mention", 6, 18]]]
] as const)("token ranges in %p", (text, expected) => {
  expect(tokenRanges(text, KNOWN).map(({ kind, start, end }) => [kind, start, end])).toEqual(
    expected.map((range) => [...range])
  )
})

test("quotes travel as embedded text resources named by their source", () => {
  const reply = contextAttachment({ label: "Reply", text: QUOTE, source: { kind: "selection" } })
  const file = contextAttachment({ label: "src/a.ts:3-4", text: QUOTE, source: { kind: "file", uri: "src/a.ts", line: 3 } })
  const page = contextAttachment({ label: "button", text: QUOTE, source: { kind: "browser", uri: "http://127.0.0.1/" } })
  expect(promptBlocks({ text: "", attachments: [reply, file, page] })).toEqual(
    ["context:Reply", "src/a.ts#L3", "http://127.0.0.1/"].map((uri) => ({
      type: "resource",
      resource: { uri, mimeType: "text/plain", text: QUOTE }
    }))
  )
  expect(hasPrompt({ text: "", attachments: [reply] })).toBe(true)
})

test.each([
  [[MAX_CONTEXT_BYTES], null],
  [[MAX_CONTEXT_BYTES + 1], CONTEXT_TOO_LARGE],
  [Array(MAX_CONTEXT_TOTAL_BYTES / MAX_CONTEXT_BYTES).fill(MAX_CONTEXT_BYTES), null],
  [[...Array(MAX_CONTEXT_TOTAL_BYTES / MAX_CONTEXT_BYTES).fill(MAX_CONTEXT_BYTES), 1], CONTEXTS_TOO_LARGE]
] as const)("quote limits for sizes %p", (sizes, refusal) => {
  const attachments = sizes.map((size) => contextAttachment({ label: "Reply", text: "é".repeat(size / 2) + "a".repeat(size % 2) }))
  expect(draftRefusal({ text: "", attachments })).toBe(refusal)
})

test("quotes do not count against the file attachment limit", () => {
  const quotes = Array.from({ length: 2 }, () => contextAttachment({ label: "Reply", text: QUOTE }))
  expect(draftRefusal({ text: "", attachments: [...Array(MAX_ATTACHMENTS).fill(IMAGE), ...quotes] })).toBeNull()
})

const MARKED: ImageAttachment = {
  ...IMAGE,
  data: "bWFya2Vk",
  marks: {
    original: { mimeType: IMAGE.mimeType, data: IMAGE.data, size: IMAGE.size },
    list: [{ kind: "marker", color: "red", size: "medium", at: { x: 4, y: 5 }, n: 1 }],
    width: 640,
    height: 480
  }
}

test("an image with marks sends the marked image, then what the marks are", () => {
  const plain = { ...IMAGE, id: "plain" }
  expect(promptBlocks({ text: "", attachments: [MARKED, plain] })).toEqual([
    { type: "image", mimeType: "image/png", data: "bWFya2Vk" },
    {
      type: "resource",
      resource: {
        uri: "attachment:image/Marks%20on%20sample.png",
        mimeType: "text/plain",
        text: 'Marks the user drew on image "sample.png" (640×480 px), positions in its pixels from the top left:\n- red marker 1 at (4, 5)'
      }
    },
    { type: "image", mimeType: "image/png", data: "YWJj" }
  ])
  expect(promptLabel({ text: "", attachments: [MARKED, plain] })).toBe(
    "[Image: sample.png, with marks]\n[Image: sample.png]"
  )
})

test("the text about marks counts toward the message's text limit", () => {
  const text = marksText(MARKED)!
  const filler = "x".repeat(MAX_TEXT_BYTES - byteLength(text))
  expect(draftRefusal({ text: filler, attachments: [IMAGE] })).toBeNull()
  expect(draftRefusal({ text: filler, attachments: [MARKED] })).toBeNull()
  expect(draftRefusal({ text: `${filler}x`, attachments: [MARKED] })).toBe(TEXT_TOO_LARGE)
})

const NOTE = "1 web embed shows as an empty box."
const NOTED: ImageAttachment = { ...IMAGE, note: NOTE }

test("an image with a note sends the image, then the note, which counts toward the text limit", () => {
  expect(promptBlocks({ text: "", attachments: [NOTED] })).toEqual([
    { type: "image", mimeType: "image/png", data: "YWJj" },
    { type: "resource", resource: { uri: "attachment:image/Note%20on%20sample.png", mimeType: "text/plain", text: NOTE } }
  ])
  const filler = "x".repeat(MAX_TEXT_BYTES - byteLength(NOTE))
  expect(draftRefusal({ text: filler, attachments: [NOTED] })).toBeNull()
  expect(draftRefusal({ text: `${filler}x`, attachments: [NOTED] })).toBe(TEXT_TOO_LARGE)
})

const QUOTED = { label: "resource.md", text: "quoted text" }

test.each([
  ["the same name and text", QUOTED, []],
  ["the same name with other text", { ...QUOTED, text: "other text" }, ["other text"]],
  ["another name with the same text", { ...QUOTED, label: "other.md" }, [QUOTED.text]],
])("a context with %s as one the draft quotes adds %p", (_, context, added) => {
  const draft = { text: "", attachments: [contextAttachment(QUOTED)] }

  expect(unquoted(draft, [context]).map((item) => item.text)).toEqual(added)
})

const REFUSED: Draft = { text: "Plan the migration.", attachments: [textAttachment("notes")] }
const NEWER: Draft = { text: "And the rollback.", attachments: [textAttachment("rollback")] }

test.each<[string, Draft, Draft]>([
  ["an empty box", EMPTY_DRAFT, EMPTY_DRAFT],
  ["newer text before it", NEWER, NEWER],
  ["the same text before it", { text: REFUSED.text, attachments: [] }, { text: REFUSED.text, attachments: [] }],
])("taking back a draft joined after %s leaves what was there", (_, before, left) => {
  expect(withoutDraft(joinedDrafts(before, REFUSED), REFUSED)).toEqual(left)
})

test("taking back a draft whose text was edited away still takes its attachments", () => {
  expect(withoutDraft({ text: "rewritten", attachments: [...NEWER.attachments, ...REFUSED.attachments] }, REFUSED)).toEqual({
    text: "rewritten",
    attachments: NEWER.attachments,
  })
})

const PASTE: Paste = { id: 1, text: "line one\nline two\nline three" }
const CHIPPED: Draft = { text: `Review ${pasteLabel(PASTE)} now`, attachments: [], pastes: [PASTE] }
const EXPANDED = `Review ${PASTE.text} now`

const CHIP_START = "Review ".length
const FOLDS = { caudra: { pasteRanges: [{ start: CHIP_START, end: CHIP_START + PASTE.text.length }] } }
const EMOJI_PASTE: Paste = { id: 1, text: "😀 one\ntwo 😀\nthree" }
const EMOJI_CHIPPED: Draft = { text: `😀 Review ${pasteLabel(EMOJI_PASTE)} 😀 now`, attachments: [], pastes: [EMOJI_PASTE] }

test("a draft with chips sends and shows one block of expanded text, which names where each chip's text lies", () => {
  expect(promptBlocks(CHIPPED)).toEqual([{ type: "text", text: EXPANDED, _meta: FOLDS }])
  expect(promptLabel(CHIPPED)).toBe(EXPANDED)
})

test("a draft without chips sends its text block without paste ranges", () => {
  expect(promptBlocks({ text: TEXT, attachments: [] })).toEqual([{ type: "text", text: TEXT }])
})

test.each([
  ["ASCII", CHIPPED],
  ["emoji around and inside the paste", EMOJI_CHIPPED]
])("a draft with chips in %s folds back from the blocks it sends", (_, draft) => {
  expect(draftFromBlocks(promptBlocks(draft))).toEqual(draft)
})

test("paste ranges of a later text block fold where its text joins the draft", () => {
  const mention: ContentBlock = { type: "resource_link", name: "src/a.ts", uri: "file:///project/src/a.ts" }
  const blocks: ContentBlock[] = [{ type: "text", text: TEXT }, mention, ...promptBlocks(CHIPPED)]
  expect(draftFromBlocks(blocks)).toMatchObject({ text: `${TEXT}\n${CHIPPED.text}`, pastes: [PASTE] })
})

test.each<[string, unknown]>([
  ["not a list", { caudra: { pasteRanges: "0-4" } }],
  ["not under caudra", { pasteRanges: FOLDS.caudra.pasteRanges }],
  ["a negative start", { caudra: { pasteRanges: [{ start: -1, end: 4 }] } }],
  ["a fractional end", { caudra: { pasteRanges: [{ start: 0, end: 4.5 }] } }],
  ["an end past the text", { caudra: { pasteRanges: [{ start: 0, end: EXPANDED.length + 1 }] } }],
  ["an empty range", { caudra: { pasteRanges: [{ start: 2, end: 2 }] } }],
  ["a missing end", { caudra: { pasteRanges: [{ start: 0 }] } }]
])("paste ranges that are %s fold nothing", (_, meta) => {
  expect(draftFromBlocks([{ type: "text", text: EXPANDED, _meta: meta as Record<string, unknown> }])).toEqual({ text: EXPANDED, attachments: [] })
})

test("a paste range that splits an emoji is dropped, and a valid one beside it still folds", () => {
  const { text } = expandedText(EMOJI_CHIPPED)
  const start = text.indexOf(EMOJI_PASTE.text)
  const split = { start: 1, end: 3 }
  const meta = { caudra: { pasteRanges: [split, { start, end: start + EMOJI_PASTE.text.length }] } }
  expect(draftFromBlocks([{ type: "text", text, _meta: meta }])).toEqual(EMOJI_CHIPPED)
})

test("the text chips hold counts toward the message's text limit", () => {
  const filler = "x".repeat(MAX_TEXT_BYTES - byteLength(EXPANDED))
  expect(draftRefusal({ ...CHIPPED, text: `${CHIPPED.text}${filler}` })).toBeNull()
  expect(draftRefusal({ ...CHIPPED, text: `${CHIPPED.text}${filler}x` })).toBe(TEXT_TOO_LARGE)
})

test("a draft joined after one with chips renumbers its own, and taking it back leaves the first's text", () => {
  const joined = joinedDrafts(CHIPPED, CHIPPED)
  expect(joined).toEqual({
    text: `${CHIPPED.text}\nReview ${pasteLabel({ ...PASTE, id: 2 })} now`,
    attachments: [],
    pastes: [PASTE, { ...PASTE, id: 2 }]
  })
  const second = EXPANDED.length + 1 + CHIP_START
  expect(promptBlocks(joined)).toEqual([{
    type: "text",
    text: `${EXPANDED}\n${EXPANDED}`,
    _meta: { caudra: { pasteRanges: [...FOLDS.caudra.pasteRanges, { start: second, end: second + PASTE.text.length }] } }
  }])
  expect(withoutDraft(joined, CHIPPED)).toEqual({ ...CHIPPED, pastes: joined.pastes })
})

const PROSE: Draft = { text: `Quoting ${pasteLabel(PASTE)} as typed`, attachments: [] }

test.each<[string, Draft, Draft]>([
  ["two drafts with chips of the same id", CHIPPED, CHIPPED],
  ["prose naming the first draft's chip", CHIPPED, PROSE],
  ["prose naming the second draft's chip", PROSE, CHIPPED],
  ["prose naming a paste the first draft keeps only for undo", { text: "Earlier", attachments: [], pastes: [PASTE] }, PROSE]
])("joining %s expands to the two drafts expanded and joined", (_, first, second) => {
  const joined = joinedDrafts(first, second)
  expect(expandedText(joined).text).toBe([expandedText(first).text, expandedText(second).text].join("\n"))
  expect(chipRanges(joined)).toHaveLength(chipRanges(first).length + chipRanges(second).length)
})

test("taking back a draft whose chip text was folded differently still finds it", () => {
  const before: Draft = { text: "Earlier", attachments: [] }
  const whole: Draft = { text: `Earlier\n${EXPANDED}`, attachments: [] }
  expect(withoutDraft(whole, CHIPPED)).toEqual(before)
})

const ORIGINAL_TEXT = "quoted line"
const EDITED_TEXT = "edited line\nand more"
const PDF_BLOB: Attachment = { id: "pdf", kind: "resource", name: "a.pdf", size: 3, block: { type: "resource", resource: { uri: "attachment:pdf/a.pdf", mimeType: "application/pdf", blob: "AAAA" } } }
const EMBEDDED: Attachment = { id: "doc", kind: "resource", name: "notes.md", size: ORIGINAL_TEXT.length, block: { type: "resource", resource: { uri: "mcp://docs/notes.md", mimeType: "text/markdown", text: ORIGINAL_TEXT } } }

test.each([
  contextAttachment({ label: "Quote", text: ORIGINAL_TEXT }),
  textAttachment(ORIGINAL_TEXT),
  { ...textAttachment(ORIGINAL_TEXT), inline: true as const },
  EMBEDDED
])("editing an attachment's text changes what it sends and its size", (attachment) => {
  expect(attachmentText(attachment)).toBe(ORIGINAL_TEXT)
  const edited = withText(attachment, EDITED_TEXT)
  expect(attachmentText(edited)).toBe(EDITED_TEXT)
  expect(edited.size).toBe(byteLength(EDITED_TEXT))
  expect(JSON.stringify(promptBlocks({ text: "", attachments: [edited] }))).toContain(JSON.stringify(EDITED_TEXT))
})

test.each([fileMention("/project", "src/a.ts")!, PDF_BLOB])("links and binary files have no text to edit", (attachment) => {
  expect(attachmentText(attachment)).toBeNull()
  expect(withText(attachment, EDITED_TEXT)).toBe(attachment)
  expect(sentHeading(attachment)).toBeNull()
})

test.each([
  [contextAttachment({ label: "src/a.ts:3", text: ORIGINAL_TEXT, source: { kind: "file", uri: "src/a.ts", line: 3 } }), "--- src/a.ts#L3 ---"],
  [contextAttachment({ label: "Reply", text: ORIGINAL_TEXT, source: { kind: "selection" } }), "--- context:Reply ---"],
  [EMBEDDED, "--- mcp://docs/notes.md ---"],
  [{ ...textAttachment(ORIGINAL_TEXT), inline: true as const }, null]
] as const)("the heading an attachment's text goes under is the one its block sends", (attachment, heading) => {
  expect(sentHeading(attachment)).toBe(heading)
})

test.each([
  ["file:///project/src/my%20file.ts", "/project/src/my file.ts"],
  ["https://example.com/a.ts", null],
  ["context:Quote", null]
])("%s names a path only when it is a file URI", (uri, path) => {
  expect(fileUriPath(uri)).toBe(path)
})
