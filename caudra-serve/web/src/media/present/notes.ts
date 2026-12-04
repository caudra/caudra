import { byteLength } from "@/composer/draft"
import { DRAWING_LIMITS } from "@/drawing/limits"
import { MAX_STEP } from "@/drawing/slide-limits"
import { isFields, type Fields } from "@/drawing/restore"
import { saveConflict } from "@/media/sheet"
import { STEP_MARKER } from "../drawing-print"
import type { WriteDrawing } from "../drawing-saver"
import { CUSTOM_DATA_NOT_FIELDS, notChanged, NOTES_MOVED, SLIDE_DATA_NOT_FIELDS } from "../drawing-words"
import { changedFrame, DeckRefusal, type DeckChange } from "./change"

/** Where a notes segment stands against the step Present shows: it belongs to a step already passed,
 * to the step shown, or to one still to come. */
export type SegmentState = "past" | "current" | "future"

/** The smallest, largest, default, and step of the notes' font size, in CSS pixels. */
export const NOTES_FONT = { least: 12, most: 40, initial: 18, by: 2 } as const
export const NOTES_FONT_KEY = "caudra-present-notes-font"
/** The most bytes a slide's notes hold, as the `drawing` module bounds any text. */
export const MAX_NOTES_BYTES = DRAWING_LIMITS.textBytes
/** The most parts between `[step]` markers the presenter's view shows. */
const MAX_SHOWN_SEGMENTS = MAX_STEP + 1
/** The bound of the random `versionNonce` Excalidraw gives a changed element. */
const NONCE_BOUND = 2 ** 31
/** The replacement character a character cut mid-way decodes to. */
const SPLIT_CHARACTER = /\uFFFD$/
const encoder = new TextEncoder()
const decoder = new TextDecoder()

/** The parts of `notes` between `[step]` markers: part k belongs to step k, part 0 to the slide
 * before any step. Notes past the bytes a slide's notes hold, or past the steps a slide has, are
 * left out, and `cut` says so. */
export function noteSegments(notes: string): { segments: string[]; cut: boolean } {
  const kept = notesFit(notes) ? notes : leadingBytes(notes, MAX_NOTES_BYTES)
  const segments = kept.split(STEP_MARKER, MAX_SHOWN_SEGMENTS + 1)
  const cut = kept !== notes || segments.length > MAX_SHOWN_SEGMENTS
  return { segments: segments.slice(0, MAX_SHOWN_SEGMENTS), cut }
}

/** The longest start of `text` that fits in `bytes` bytes of UTF-8 without splitting a character. */
function leadingBytes(text: string, bytes: number): string {
  return decoder.decode(encoder.encode(text).subarray(0, bytes)).replace(SPLIT_CHARACTER, "")
}

export function segmentState(segment: number, step: number): SegmentState {
  return segment < step ? "past" : segment === step ? "current" : "future"
}

/** Whether notes of `text` fit what a slide's notes hold. */
export function notesFit(text: string): boolean {
  return byteLength(text) <= MAX_NOTES_BYTES
}

/** The notes font size one `by` step from `size`, kept within the bounds. */
export function notesFontStep(size: number, by: 1 | -1): number {
  return Math.max(NOTES_FONT.least, Math.min(NOTES_FONT.most, size + by * NOTES_FONT.by))
}

/** The font size the page keeps for notes, or the default. */
export function storedNotesFont(storage: Pick<Storage, "getItem">): number {
  const size = Number(storage.getItem(NOTES_FONT_KEY))
  return Number.isInteger(size) && size >= NOTES_FONT.least && size <= NOTES_FONT.most ? size : NOTES_FONT.initial
}

/** A frame's `customData` with its slide's notes set to `notes`, or without notes when they are
 * blank, dropping `slide` and `customData` once they hold nothing. Throws `DeckRefusal` when
 * `customData` or its `slide` is there but not an object, as nothing of it would be kept. */
export function withNotes(customData: unknown, notes: string): Fields | undefined {
  if (customData != null && !isFields(customData)) throw new DeckRefusal(notChanged(CUSTOM_DATA_NOT_FIELDS))
  const { slide, ...custom }: Fields = isFields(customData) ? customData : {}
  if (slide != null && !isFields(slide)) throw new DeckRefusal(notChanged(SLIDE_DATA_NOT_FIELDS))
  const { notes: _, ...settings }: Fields = isFields(slide) ? slide : {}
  const kept = notes.trim() === "" ? settings : { ...settings, notes }
  const changed = Object.keys(kept).length > 0 ? { ...custom, slide: kept } : custom
  return Object.keys(changed).length > 0 ? changed : undefined
}

/** The notes of a frame `element`, empty when it holds none. */
export function notesOf(element: Fields): string {
  const slide = isFields(element.customData) ? element.customData.slide : undefined
  return isFields(slide) && typeof slide.notes === "string" ? slide.notes : ""
}

/** The notes of a frame changed since the presenter started to edit them: `notes` are those it holds now. */
export class NotesMoved extends DeckRefusal {
  readonly notes: string

  constructor(notes: string) {
    super(NOTES_MOVED)
    this.notes = notes
  }
}

/** The drawing file `text` with the notes of the frame `frame` set to `notes`, the frame at its next
 * version as an editor would leave it, as `changedFrame` writes it. Throws `NotesMoved` when the frame
 * no longer holds the notes `base` the edit started from. */
export function fileWithNotes(text: string, frame: string, notes: string, base: string, now = Date.now(), nonce = Math.floor(Math.random() * NONCE_BOUND)): string {
  return changedFrame(text, frame, (elements, index) => {
    const element = elements[index]!
    const current = notesOf(element)
    if (current !== base) throw new NotesMoved(current)
    return elements.with(index, { ...element, customData: withNotes(element.customData, notes), version: (typeof element.version === "number" ? element.version : 0) + 1, versionNonce: nonce, updated: now })
  })
}

/** A version of a drawing file: its text and its hash. */
export interface FileVersion {
  text: string
  hash: string
}

/** Writes `change` of the version of the drawing file `file` holds over that version. When the file
 * changed since, makes the change once more to the version `latest` reads, so it joins whatever else
 * changed, unless the change refuses that version. Answers the hash of the file written. */
export async function writeChange(file: FileVersion, change: DeckChange, write: WriteDrawing, latest: () => Promise<FileVersion>): Promise<string> {
  const written = async (version: FileVersion) => write(change(version.text), version.hash)
  try {
    return await written(file)
  } catch (error) {
    if (!saveConflict(error)) throw error
    return written(await latest())
  }
}
