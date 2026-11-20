import type { DeferredOutput, OutputPage } from "@/acp/structured"
import { byteSize } from "@/chat/tools/output"

export const MAX_OUTPUT_BYTES = 32 * 1024 * 1024
/** How much of the first page a preview reads out. */
const PREVIEW_CHARS = 4096
export const LOAD_FULL = "Load full output"
const PREVIEW_OF = "Preview"
export const OUTPUT_CHANGED = "The output changed. Close and reopen this card."
export const PAGE_INCOMPLETE = "The output page is incomplete. Retry loading it."
/** A JSON string literal, closed or cut off where the page ends. */
const STRING_LITERAL = /"((?:[^"\\]|\\.)*)("?)/g
const PARTIAL_ESCAPE = /\\(?:u[0-9a-fA-F]{0,3})?$/
const KEY_FOLLOWS = /^\s*:/
const UTF8 = new TextEncoder()

function decoded(body: string): string {
  try {
    return JSON.parse(`"${body.replace(PARTIAL_ESCAPE, "")}"`) as string
  } catch {
    return body
  }
}

/** The start of a JSON value of which only the first page arrived, as its
 * readers would read it: the text of its string values, the last one perhaps
 * cut short, never parsed whole and never more than `PREVIEW_CHARS` long. */
export function readablePreview(json: string): string {
  let preview = ""
  for (const match of json.matchAll(STRING_LITERAL)) {
    const closed = match[2] === "\""
    if (closed && KEY_FOLLOWS.test(json.slice(match.index + match[0].length))) continue
    const text = decoded(match[1])
    if (text === "") continue
    preview += preview === "" ? text : `\n${text}`
    if (preview.length >= PREVIEW_CHARS) return preview.slice(0, PREVIEW_CHARS)
  }
  return preview
}

/** What a preview says it shows: how many characters, of how large an output. */
export function previewCaption(characters: number, bytes: number): string {
  return `${PREVIEW_OF} · the first ${characters.toLocaleString()} characters of ${byteSize(bytes)}`
}

/** Throws where `page`, asked for at `start`, is not the next whole page of `deferred`. */
export function checkPage(page: OutputPage, deferred: DeferredOutput, start: number) {
  if (page.handle !== deferred.handle || page.bytes !== deferred.bytes || page.offset !== start || (page.nextOffset !== null && (page.nextOffset <= start || page.nextOffset > deferred.bytes)))
    throw new Error(OUTPUT_CHANGED)
  if (UTF8.encode(page.text).length !== (page.nextOffset ?? page.bytes) - start) throw new Error(PAGE_INCOMPLETE)
}
