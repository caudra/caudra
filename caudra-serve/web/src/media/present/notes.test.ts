import { expect, test } from "bun:test"

import { Refused } from "@/lib/api"
import { SAVE_CONFLICTS } from "@/media/sheet"
import { MAX_STEP } from "@/drawing/slide-limits"
import { CUSTOM_DATA_NOT_FIELDS, FRAME_GONE, notChanged, SLIDE_DATA_NOT_FIELDS } from "../drawing-words"
import { DeckRefusal } from "./change"
import { fileWithNotes, MAX_NOTES_BYTES, NOTES_FONT, notesFit, notesFontStep, noteSegments, NotesMoved, segmentState, storedNotesFont, withNotes, writeChange } from "./notes"

test.each([
  ["Open with the goal.", ["Open with the goal."]],
  ["Intro[step]First point[step]Second", ["Intro", "First point", "Second"]],
  ["[step]Only on the first step", ["", "Only on the first step"]],
  ["", [""]],
])("%p splits into %o", (notes, segments) => {
  expect(noteSegments(notes)).toEqual({ segments, cut: false })
})

test("notes past the bytes notes hold or past the steps a slide has show cut", () => {
  const long = noteSegments("x".repeat(MAX_NOTES_BYTES + 1))
  const stepped = noteSegments("[step]".repeat(MAX_STEP + 1))
  expect([long.segments[0]!.length, long.cut, stepped.segments.length, stepped.cut]).toEqual([MAX_NOTES_BYTES, true, MAX_STEP + 1, true])
})

test("at step 1, the part before it is past, its own part current, and the rest to come", () => {
  expect([0, 1, 2].map((segment) => segmentState(segment, 1))).toEqual(["past", "current", "future"])
})

test("notes fit up to the bytes a drawing's text holds", () => {
  expect([notesFit("x".repeat(MAX_NOTES_BYTES)), notesFit("é".repeat(MAX_NOTES_BYTES / 2 + 1))]).toEqual([true, false])
})

test("the notes font steps within its bounds, and an unknown stored size reads as the default", () => {
  expect([notesFontStep(NOTES_FONT.most, 1), notesFontStep(NOTES_FONT.least, -1), notesFontStep(NOTES_FONT.initial, 1)]).toEqual([NOTES_FONT.most, NOTES_FONT.least, NOTES_FONT.initial + NOTES_FONT.by])
  expect(storedNotesFont({ getItem: () => "huge" })).toBe(NOTES_FONT.initial)
  expect(storedNotesFont({ getItem: () => String(NOTES_FONT.least) })).toBe(NOTES_FONT.least)
})

test("notes go into the frame's slide settings beside the others, and blank notes leave", () => {
  const custom = { other: 1, slide: { hidden: false, notes: "old" } }
  expect(withNotes(custom, "new")).toEqual({ other: 1, slide: { hidden: false, notes: "new" } })
  expect(withNotes(custom, "  ")).toEqual({ other: 1, slide: { hidden: false } })
  expect(withNotes(undefined, "new")).toEqual({ slide: { notes: "new" } })
  expect(withNotes({ other: 1, slide: { notes: "old" } }, ""), "an emptied slide").toEqual({ other: 1 })
  expect(withNotes({ slide: { notes: "old" } }, ""), "emptied customData").toBeUndefined()
})

test.each([
  ["a customData that is not an object", "mine", CUSTOM_DATA_NOT_FIELDS],
  ["a slide that is not an object", { slide: [1] }, SLIDE_DATA_NOT_FIELDS],
])("notes are not written into %s, which stays as it is", (_, customData, reason) => {
  const text = fileOf({ id: "f", type: "frame", customData })
  expect(() => fileWithNotes(text, "f", "Hello", "")).toThrow(new DeckRefusal(notChanged(reason)))
})

test("notes past the bytes notes hold are cut on a character, counting bytes", () => {
  const { segments, cut } = noteSegments("é".repeat(MAX_NOTES_BYTES))
  expect([segments[0]!.length, cut]).toEqual([MAX_NOTES_BYTES / 2, true])
})

test("a file with new notes holds them on its frame, at the frame's next version, and nothing else changes", () => {
  const box = { id: "box", type: "rectangle", version: 3 }
  const frame = { id: "f", type: "frame", version: 7, versionNonce: 1, customData: { slide: { transition: "zoom" } } }
  const text = JSON.stringify({ type: "excalidraw", version: 2, elements: [box, frame], files: {} })
  const written = JSON.parse(fileWithNotes(text, "f", "Say hello.", "", 42, 9))
  expect(written).toEqual({ type: "excalidraw", version: 2, elements: [box, { ...frame, version: 8, versionNonce: 9, updated: 42, customData: { slide: { transition: "zoom", notes: "Say hello." } } }], files: {} })
  expect(() => fileWithNotes(text, "gone", "x", "")).toThrow(FRAME_GONE)
  expect(() => fileWithNotes(text, "box", "x", ""), "a frame that is not a slide's").toThrow(FRAME_GONE)
})

test("notes changed since the edit started are not saved over", () => {
  const text = fileOf({ id: "f", type: "frame", customData: { slide: { notes: "Theirs" } } })
  expect(() => fileWithNotes(text, "f", "Mine", "Before")).toThrow(NotesMoved)
  expect(notesIn(fileWithNotes(text, "f", "Mine", "Theirs"), "f")).toBe("Mine")
})

const fileOf = (...elements: object[]) => JSON.stringify({ type: "excalidraw", version: 2, elements })
const notesIn = (text: string, frame: string) => (JSON.parse(text) as { elements: { id: string; customData?: { slide?: { notes?: string } } }[] }).elements.find(({ id }) => id === frame)?.customData?.slide?.notes

test("notes save over the version the presenter read, and into the latest one when the file changed since", async () => {
  const frame = { id: "f", type: "frame" }
  const changed = fileOf(frame, { id: "added", type: "rectangle" })
  const writes: { text: string; base: string }[] = []
  const write = async (text: string, base: string) => {
    writes.push({ text, base })
    if (base === "old") throw new Refused("changed", SAVE_CONFLICTS.values().next().value!)
    return "written"
  }
  expect(await writeChange({ text: fileOf(frame), hash: "old" }, (text) => fileWithNotes(text, "f", "Hello", ""), write, async () => ({ text: changed, hash: "new" }))).toBe("written")
  expect(writes.map(({ base }) => base)).toEqual(["old", "new"])
  const saved = JSON.parse(writes[1]!.text) as { elements: { id: string }[] }
  expect([saved.elements.map(({ id }) => id), notesIn(writes[1]!.text, "f")]).toEqual([["f", "added"], "Hello"])
})

test("notes for a frame the file no longer holds are not saved, and another failure goes up as it is", async () => {
  const never = () => Promise.reject(new Error("read"))
  await expect(writeChange({ text: fileOf(), hash: "h" }, (text) => fileWithNotes(text, "f", "x", ""), async () => "w", never)).rejects.toThrow(FRAME_GONE)
  const offline = new Error("offline")
  await expect(writeChange({ text: fileOf({ id: "f", type: "frame" }), hash: "h" }, (text) => fileWithNotes(text, "f", "x", ""), () => Promise.reject(offline), never)).rejects.toBe(offline)
})
