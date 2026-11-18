import { expect, test } from "bun:test"

import { ATTACHMENTS_TOO_LARGE, textAttachment } from "@/composer/draft"
import type { LocalFile } from "~/composer/pick-attachment"
import type { SharedContent } from "../../modules/intents"
import { sharedDraft, sharedText, UNREADABLE_SHARE } from "./shared-draft"

const LINK = "https://example.test/article"
const TITLE = "An article"
const UNSUPPORTED = "Use a PNG, JPEG, WebP or GIF image."
const NOTES = { uri: "file:///cache/shared/0-notes.txt", name: "notes.txt", mime: "text/plain", size: 5 }
const PHOTO = { uri: "file:///cache/shared/1-photo.heic", name: "photo.heic", mime: "image/heic", size: 9 }

function shared(content: Partial<SharedContent>): SharedContent {
  return { text: null, subject: null, files: [], refusal: null, ...content }
}

test.each<[string, Partial<SharedContent>, string]>([
  ["a subject goes above the text", { subject: TITLE, text: LINK }, `${TITLE}\n${LINK}`],
  ["a subject the text holds is not repeated", { subject: TITLE, text: `${TITLE} ${LINK}` }, `${TITLE} ${LINK}`],
  ["text alone stays as it is", { text: LINK }, LINK],
  ["a subject alone becomes the text", { subject: TITLE }, TITLE],
  ["nothing gives no text", {}, ""],
])("%s", (_, content, expected) => {
  expect(sharedText(shared(content))).toBe(expected)
})

test("files become attachments, and those it cannot read say why", async () => {
  const read = async (file: LocalFile) => {
    if (file.type !== "text/plain") throw new Error(UNSUPPORTED)
    return textAttachment(file.uri)
  }

  const { draft, problems } = await sharedDraft(shared({ text: LINK, files: [NOTES, PHOTO], refusal: "size" }), read)

  expect(draft.text).toBe(LINK)
  expect(draft.attachments.map((item) => item.kind === "text" && item.text)).toEqual([NOTES.uri])
  expect(problems).toEqual([ATTACHMENTS_TOO_LARGE, `${PHOTO.name}: ${UNSUPPORTED}`])
})

test("a file the phone could not copy says so once", async () => {
  const { problems } = await sharedDraft(shared({ refusal: "unreadable" }), async () => textAttachment(""))

  expect(problems).toEqual([UNREADABLE_SHARE])
})
