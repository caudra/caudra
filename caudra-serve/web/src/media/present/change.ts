import { byteLength } from "@/composer/draft"
import { isFields, type Fields } from "@/drawing/restore"
import { openDrawing, readOnlyReasons } from "@/drawing/scene"
import { slidesOf } from "@/drawing/slides"
import { changeRefused, FRAME_GONE, notChanged, readOnlyText } from "../drawing-words"

const DEFAULT_INDENT = 2
/** The start of a drawing file laid out over lines: its opening brace, the line break, and the
 * indent of the first field. */
const LAID_OUT = /^\{(\r?\n)([ \t]*)/
const LINE_BREAK = /\n/g

/** Why Present writes no change to a drawing file. */
export class DeckRefusal extends Error {}

/** A change Present makes to the text of a drawing file. Throws `DeckRefusal` for a file it does not
 * change. */
export type DeckChange = (text: string) => string

/** The drawing file `text` with its elements as `edit` answers them from the elements and the index
 * of the live frame `frame`, laid out as `text` is. Throws `DeckRefusal` when the file does not open
 * here as a drawing to edit, holds no such frame, or would not open here once changed, as Present
 * never writes what the viewer would refuse to open. */
export function changedFrame(text: string, frame: string, edit: (elements: readonly Fields[], index: number) => readonly Fields[]): string {
  const elements = editableElements(text, notChanged)
  const index = elements.findIndex((element) => element.id === frame && !element.isDeleted)
  if (index < 0 || !slidesOf(elements).some(({ id }) => id === frame)) throw new DeckRefusal(FRAME_GONE)
  const changed = laidOutAs(text, { ...(JSON.parse(text) as Fields), elements: edit(elements, index) })
  editableElements(changed, changeRefused)
  return changed
}

/** The elements of the drawing file `text`, or a `DeckRefusal` that `refusal` words when the file does
 * not open here as a drawing to edit. */
function editableElements(text: string, refusal: (reason: string) => string): Fields[] {
  const opened = openDrawing(text, byteLength(text))
  if ("refused" in opened) throw new DeckRefusal(refusal(opened.refused))
  const readOnly = readOnlyReasons(opened)
  if (readOnly.length > 0) throw new DeckRefusal(readOnlyText(readOnly))
  const file = JSON.parse(text) as Fields
  return Array.isArray(file.elements) ? file.elements.filter(isFields) : []
}

/** `value` as the text of a drawing file laid out as `text` is: on one line, or over lines with its
 * indent and line breaks, ending in a line break when it does. */
function laidOutAs(text: string, value: Fields): string {
  const laidOut = LAID_OUT.exec(text)
  if (laidOut === null) return JSON.stringify(value)
  const [, lineBreak, indent] = laidOut
  const lines = JSON.stringify(value, null, indent || DEFAULT_INDENT)
  const ended = text.endsWith("\n") ? `${lines}\n` : lines
  return lineBreak === "\n" ? ended : ended.replace(LINE_BREAK, lineBreak!)
}
