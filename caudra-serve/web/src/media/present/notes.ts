import { byteLength } from "@/composer/draft"
import { DRAWING_LIMITS } from "@/drawing/limits"
import { isFields, type Fields } from "@/drawing/restore"
import { saveConflict } from "@/media/sheet"
import { STEP_MARKER } from "../drawing-print"
import type { WriteDrawing } from "../drawing-saver"
import { FRAME_GONE } from "../drawing-words"

/** Where a notes segment stands against the step Present shows: it belongs to a step already passed,
 * to the step shown, or to one still to come. */
export type SegmentState = "past" | "current" | "future"

/** The smallest, largest, default, and step of the notes' font size, in CSS pixels. */
export const NOTES_FONT = { least: 12, most: 40, initial: 18, by: 2 } as const
export const NOTES_FONT_KEY = "caudra-present-notes-font"
/** The most bytes a slide's notes hold, as the `drawing` module bounds any text. */
export const MAX_NOTES_BYTES = DRAWING_LIMITS.textBytes
const JSON_INDENT = 2
/** The bound of the random `versionNonce` Excalidraw gives a changed element. */
const NONCE_BOUND = 2 ** 31

/** The parts of `notes` between `[step]` markers: part k belongs to step k, part 0 to the slide
 * before any step. */
export function noteSegments(notes: string): string[] {
  return notes.split(STEP_MARKER)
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
 * blank. */
export function withNotes(customData: unknown, notes: string): Fields {
  const custom = isFields(customData) ? customData : {}
  const { notes: _, ...settings } = isFields(custom.slide) ? custom.slide : {}
  return { ...custom, slide: notes.trim() === "" ? settings : { ...settings, notes } }
}

/** The drawing file `text` with the notes of the frame `frame` set to `notes`, the frame at its next
 * version as an editor would leave it, or null when the file holds no such frame. */
export function fileWithNotes(text: string, frame: string, notes: string, now = Date.now(), nonce = Math.floor(Math.random() * NONCE_BOUND)): string | null {
  const file: unknown = JSON.parse(text)
  if (!isFields(file) || !Array.isArray(file.elements)) return null
  const index = file.elements.findIndex((element) => isFields(element) && element.id === frame && !element.isDeleted)
  if (index < 0) return null
  const element = file.elements[index] as Fields
  const elements = file.elements.with(index, { ...element, customData: withNotes(element.customData, notes), version: (typeof element.version === "number" ? element.version : 0) + 1, versionNonce: nonce, updated: now })
  return JSON.stringify({ ...file, elements }, null, JSON_INDENT)
}

/** A version of a drawing file: its text and its hash. */
export interface FileVersion {
  text: string
  hash: string
}

/** A change to the text of a drawing file, or null when the file no longer holds the slide it
 * changes. */
export type DeckChange = (text: string) => string | null

/** Writes `change` of the version of the drawing file `file` holds over that version. When the file
 * changed since, makes the change once more to the version `latest` reads, so it joins whatever else
 * changed. Answers the hash of the file written. */
export async function writeChange(file: FileVersion, change: DeckChange, write: WriteDrawing, latest: () => Promise<FileVersion>): Promise<string> {
  const written = (version: FileVersion) => {
    const text = change(version.text)
    return text === null ? Promise.reject(new Error(FRAME_GONE)) : write(text, version.hash)
  }
  try {
    return await written(file)
  } catch (error) {
    if (!saveConflict(error)) throw error
    return written(await latest())
  }
}
