import { fallbackStructure, type DiffStructure } from "#web/diff/model"
import { decode, defaultEncoding, type Encoding } from "./encoding"

/** The most lines of a side Text compares and draws. */
export const MAX_TEXT_LINES = 100_000
/** How long Text compares two sides before it gives up. */
export const TEXT_DEADLINE_MS = 30_000
export const TOO_MANY_LINES = `Text compares sides of up to ${MAX_TEXT_LINES.toLocaleString("en-US")} lines, and a side here has more. Hex still shows the bytes.`
export const TEXT_TOO_LONG = `Comparing the sides as text took longer than ${TEXT_DEADLINE_MS / 1000} seconds. Hex still shows the bytes.`
export const NOT_COMPARED_AS_TEXT = "The sides could not be compared as text."
const EMPTY = new Uint8Array()
const LINE_FEED = "\n"

/** Both sides' bytes, null for a side without the file, and the encoding chosen for them, null to
 * take the one the new side, or the old where there is no new, looks like. */
export type TextRequest = { old: Uint8Array | null; next: Uint8Array | null; encoding: Encoding | null }
/** The sides decoded and compared, or why they were not, in the encoding read. */
export type TextAnswer = { encoding: Encoding } & ({ old: string; next: string; structure: DiffStructure } | { refused: string })

/** The sides of `request` decoded and compared line by line, or refused past `MAX_TEXT_LINES`
 * before any comparing. */
export function comparedText({ old, next, encoding }: TextRequest): TextAnswer {
  const read = encoding ?? defaultEncoding(next ?? old ?? EMPTY)
  const [before, after] = [decode(old ?? EMPTY, read), decode(next ?? EMPTY, read)]
  if (pastLines(before) || pastLines(after)) return { encoding: read, refused: TOO_MANY_LINES }
  return { encoding: read, old: before, next: after, structure: fallbackStructure(before, after) }
}

/** Whether `text` holds more than `MAX_TEXT_LINES` lines, counted no further than that. */
function pastLines(text: string): boolean {
  let breaks = 0
  for (let at = text.indexOf(LINE_FEED); at !== -1; at = text.indexOf(LINE_FEED, at + 1))
    if (++breaks >= MAX_TEXT_LINES) return true
  return false
}
