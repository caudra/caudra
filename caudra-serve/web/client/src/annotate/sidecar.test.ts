import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import type { Mark } from "./marks"
import {
  SIDECAR_FORMAT,
  SIDECAR_VERSION,
  annotated,
  describeSidecar,
  isRange,
  isSidecar,
  originalPath,
  parseSidecar,
  serializeSidecar,
  sidecarMarks,
  sidecarPath,
  withNoteText,
  withSheetNote,
  withTimedNote,
  withoutNote,
  type AudioSource,
  type ImageSource,
  type Original,
  type SheetSource,
  type Sidecar,
  type VideoSource
} from "./sidecar"

interface Case {
  name: string
  original?: Original
  sidecar: unknown
  description: string[] | null
}

const SHARED_CASES = new URL("../../../../../caudra-workcell/testdata/annotation-sidecars.json", import.meta.url)
const CASES: Case[] = JSON.parse(readFileSync(SHARED_CASES, "utf8"))
const SHARED_RANGES = new URL("../../../../../caudra-workcell/testdata/annotation-ranges.json", import.meta.url)
const RANGES: { valid: string[]; invalid: string[] } = JSON.parse(readFileSync(SHARED_RANGES, "utf8"))
const CREATED = "2026-11-24T10:00:00.000Z"
const LATER = "2026-11-25T08:30:00.000Z"
const SOURCE: ImageSource = { name: "photo.png", sha256: "a".repeat(64), media: "image", width: 640, height: 480 }
const BOOK: SheetSource = { name: "budget.xlsx", sha256: "a".repeat(64), media: "sheet" }
const BOX: Mark = { kind: "rect", color: "red", size: "medium", x: 10, y: 20, width: 30, height: 40 }
const ARROW: Mark = { kind: "arrow", color: "blue", size: "small", from: { x: 0, y: 0 }, to: { x: 50, y: 60 } }
const MARKER: Mark = { kind: "marker", color: "green", size: "large", at: { x: 5, y: 6 }, n: 1 }
const TEXT_ONLY = { id: "agent-1", text: "check the logo", created: CREATED, target: { type: "image" as const, box: { x: 1, y: 2, width: 3, height: 4 } }, marks: [] }
const AUDIO: AudioSource = { name: "talk.wav", sha256: "a".repeat(64), media: "audio", duration: 754.2 }
const VIDEO: VideoSource = { name: "demo.webm", sha256: "a".repeat(64), media: "video", duration: 63.5, width: 1920, height: 1080 }

function sidecar(extra: object = {}): Sidecar {
  return {
    format: SIDECAR_FORMAT,
    version: SIDECAR_VERSION,
    source: SOURCE,
    notes: [
      { id: "n1", text: "too far left", created: CREATED, target: { type: "image", box: { x: 10, y: 20, width: 30, height: 40 } }, marks: [BOX], reviewer: "ada" },
      { id: "n2", created: CREATED, target: { type: "image", box: { x: 50, y: 60, width: 0, height: 0 } }, marks: [ARROW] }
    ],
    ...extra
  }
}

test.each(CASES.map((testCase) => [testCase.name, testCase] as const))("%s reads the same in both describers", (_name, { sidecar, original, description }) => {
  const read = parseSidecar(JSON.stringify(sidecar))
  expect(read && describeSidecar(read.sidecar, original ?? "matches").split("\n")).toEqual(description)
})

test.each([...RANGES.valid.map((range) => [range, true] as const), ...RANGES.invalid.map((range) => [range, false] as const)])(
  "%p reads as cells in both languages: %p",
  (range, valid) => {
    expect(isRange(range)).toBe(valid)
  }
)

test.each([
  ["photo.png", "photo.png.caudra.json"],
  ["shots/a b.webp", "shots/a b.webp.caudra.json"]
])("%p keeps its notes in %p", (original, path) => {
  expect(sidecarPath(original)).toBe(path)
  expect(isSidecar(path)).toBe(true)
  expect(originalPath(path)).toBe(original)
})

test.each(["photo.png", ".caudra.json", "photo.caudra.json.bak"])("%p is no sidecar", (path) => {
  expect(isSidecar(path)).toBe(false)
})

test.each(["{", "null", "[]"])("%p is unreadable", (text) => {
  expect(parseSidecar(text)).toBeNull()
})

test("a newer version opens read-only", () => {
  expect(parseSidecar(serializeSidecar(sidecar({ version: SIDECAR_VERSION + 1 })))?.readOnly).toBe(true)
  expect(parseSidecar(serializeSidecar(sidecar()))?.readOnly).toBe(false)
})

test("fields this version does not know survive a read, an edit and a write", () => {
  const read = parseSidecar(serializeSidecar(sidecar({ app: { theme: "dark" } })))!
  const edited = annotated(read.sidecar, sidecarMarks(read.sidecar), SOURCE, LATER)
  const written = JSON.parse(serializeSidecar(edited))
  expect(written.app).toEqual({ theme: "dark" })
  expect(written.notes[0].reviewer).toBe("ada")
})

test("fields this version does not know survive on notes about other media", () => {
  const audio = {
    format: SIDECAR_FORMAT,
    version: SIDECAR_VERSION,
    source: { name: "talk.mp3", sha256: "a".repeat(64), media: "audio", codec: "mp3" },
    notes: [{ id: "n1", created: CREATED, target: { type: "audio", start: 1, end: 2, speaker: "ada" }, marks: [] }]
  }
  const read = parseSidecar(JSON.stringify(audio))!
  expect(JSON.parse(serializeSidecar(withNoteText(read.sidecar, "n1", "louder")))).toEqual({
    ...audio,
    notes: [{ ...audio.notes[0], text: "louder" }]
  })
})

test("unchanged marks keep their notes as they were", () => {
  const original = sidecar()
  expect(annotated(original, sidecarMarks(original), SOURCE, LATER)).toEqual(original)
})

test("a moved mark keeps its note, whose area follows it", () => {
  const original = sidecar()
  const [box, arrow] = sidecarMarks(original)
  const moved = { ...box, x: 100, y: 200 }
  const notes = annotated(original, [moved, arrow], SOURCE, LATER).notes
  expect(notes[0]).toMatchObject({ id: "n1", text: "too far left", created: CREATED, target: { box: { x: 100, y: 200, width: 30, height: 40 } } })
  expect(notes[0].marks).toEqual([{ ...BOX, x: 100, y: 200 }])
})

test("a new mark becomes a note of its own, numbered after the others", () => {
  const original = sidecar()
  const notes = annotated(original, [...sidecarMarks(original), MARKER], SOURCE, LATER).notes
  expect(notes.at(-1)).toEqual({ id: "n3", created: LATER, target: { type: "image", box: { x: 5, y: 6, width: 0, height: 0 } }, marks: [MARKER] })
})

test("a note goes once its marks are erased, and one without marks stays", () => {
  const original = { ...sidecar(), notes: [...sidecar().notes, TEXT_ONLY] }
  const [, arrow] = sidecarMarks(original)
  expect(annotated(original, [arrow], SOURCE, LATER).notes.map((note) => note.id)).toEqual(["n2", "agent-1"])
})

test("a first edit starts a sidecar for the image", () => {
  expect(annotated(null, [BOX], SOURCE, CREATED)).toEqual({
    format: SIDECAR_FORMAT,
    version: SIDECAR_VERSION,
    source: SOURCE,
    notes: [{ id: "n1", created: CREATED, target: { type: "image", box: { x: 10, y: 20, width: 30, height: 40 } }, marks: [BOX] }]
  })
})

test("an edit records the image as it is now", () => {
  const changed = { ...SOURCE, sha256: "b".repeat(64), width: 800 }
  expect(annotated(sidecar(), sidecarMarks(sidecar()), changed, LATER).source).toEqual(changed)
})

test("new text reaches its note alone, and keeps the fields this version does not know", () => {
  const original = sidecar()
  const edited = withNoteText(original, "n1", "move it right")
  expect(edited.notes).toEqual([{ ...original.notes[0], text: "move it right" }, original.notes[1]])
})

test("a removed note takes its marks with it", () => {
  const removed = withoutNote(sidecar(), "n1")
  expect(removed.notes.map((note) => note.id)).toEqual(["n2"])
  expect(removed.notes.flatMap((note) => note.marks)).toEqual([ARROW])
})

test("a first note on audio starts a sidecar, with its times to the millisecond", () => {
  const added = withTimedNote(null, AUDIO, { start: 42.12345, end: 45.5 }, CREATED)
  expect(added).toEqual({
    format: SIDECAR_FORMAT,
    version: SIDECAR_VERSION,
    source: AUDIO,
    notes: [{ id: "n1", created: CREATED, target: { type: "audio", start: 42.123, end: 45.5 }, marks: [] }]
  })
  expect(parseSidecar(serializeSidecar(added))?.sidecar).toEqual(added)
})

test("a note on video carries the marks drawn on its frame and points at the area they cover", () => {
  const first = withTimedNote(null, VIDEO, { start: 12.5, end: 15 }, CREATED)
  const { notes } = withTimedNote(first, VIDEO, { start: 20, end: 20 }, LATER, [BOX, ARROW])
  expect(notes).toEqual([
    { id: "n1", created: CREATED, target: { type: "video", start: 12.5, end: 15 }, marks: [] },
    { id: "n2", created: LATER, target: { type: "video", start: 20, end: 20, box: { x: 10, y: 20, width: 40, height: 40 } }, marks: [BOX, ARROW] }
  ])
})

test("a note on audio carries no marks", () => {
  expect(withTimedNote(null, AUDIO, { start: 1, end: 2 }, CREATED, [BOX]).notes[0]?.marks).toEqual([])
})

test("a new note on audio is numbered after the others, and records the audio as it is now", () => {
  const kept = { ...withTimedNote(null, AUDIO, { start: 1, end: 2 }, CREATED), app: { theme: "dark" } }
  const changed: AudioSource = { ...AUDIO, sha256: "b".repeat(64), duration: 800 }
  const added = withTimedNote(kept, changed, { start: 3, end: 4 }, LATER)
  expect(added.notes.map((note) => note.id)).toEqual(["n1", "n2"])
  expect(added.source).toEqual(changed)
  expect(added.app).toEqual({ theme: "dark" })
})

test.each([Number.POSITIVE_INFINITY, Number.NaN, 2_000_000])("a duration of %p is left out of what the notes file records", (duration) => {
  const kept = withTimedNote(null, AUDIO, { start: 1, end: 2 }, CREATED)
  const written = JSON.parse(serializeSidecar(withTimedNote(kept, { ...AUDIO, duration }, { start: 3, end: 4 }, LATER)))
  expect(written.source).toEqual({ name: AUDIO.name, sha256: AUDIO.sha256, media: "audio" })
  expect(parseSidecar(JSON.stringify(written))).not.toBeNull()
})

test("the tags that tie marks to notes never reach the file", () => {
  const original = sidecar()
  expect(JSON.parse(serializeSidecar(annotated(original, sidecarMarks(original), SOURCE, LATER)))).toEqual(JSON.parse(serializeSidecar(original)))
  expect(Object.getOwnPropertySymbols(annotated(original, sidecarMarks(original), SOURCE, LATER).notes[0].marks[0])).toEqual([])
})

test("a first note on cells starts a sidecar for the workbook, which reads back as written", () => {
  const written = withSheetNote(null, "'Q1 2026'!B2:C4", BOOK, CREATED)
  expect(written).toEqual({
    format: SIDECAR_FORMAT,
    version: SIDECAR_VERSION,
    source: BOOK,
    notes: [{ id: "n1", created: CREATED, target: { type: "sheet", range: "'Q1 2026'!B2:C4" }, marks: [] }]
  })
  expect(parseSidecar(serializeSidecar(written))?.sidecar).toEqual(written)
})

test("another note on cells is numbered after the others, and records the workbook as it is now", () => {
  const changed = { ...BOOK, sha256: "b".repeat(64) }
  const first = { ...withSheetNote(null, "B2", BOOK, CREATED), reviewer: "ada" }
  const next = withSheetNote({ ...first, notes: [...first.notes, { ...first.notes[0], id: "n4" }] }, "Q2!A1", changed, LATER)
  expect(next.source).toEqual(changed)
  expect(next.reviewer).toBe("ada")
  expect(next.notes.map((note) => [note.id, note.target])).toEqual([
    ["n1", { type: "sheet", range: "B2" }],
    ["n4", { type: "sheet", range: "B2" }],
    ["n5", { type: "sheet", range: "Q2!A1" }]
  ])
})
