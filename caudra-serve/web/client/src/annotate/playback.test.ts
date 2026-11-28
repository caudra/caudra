import { expect, test } from "bun:test"

import { MAX_MARKS, type Box, type Mark, type Size } from "./marks"
import { MARKS_FULL, NOTES_FULL, contained, markedAt, markedStretch, markingPhrase, noteRefusal, type Marking } from "./playback"
import { SIDECAR_FORMAT, SIDECAR_VERSION, type Note, type Sidecar, type Stretch } from "./sidecar"

const CREATED = "2026-11-24T10:00:00.000Z"
const BOX: Mark = { kind: "rect", color: "red", size: "medium", x: 10, y: 20, width: 30, height: 40 }
const FRAME_BOX = { x: 10, y: 20, width: 30, height: 40 }
const INSTANT: Note = { id: "n1", created: CREATED, target: { type: "video", start: 2, end: 2, box: FRAME_BOX }, marks: [BOX] }
const SPAN: Note = { id: "n2", created: CREATED, target: { type: "video", start: 4, end: 6, box: FRAME_BOX }, marks: [BOX] }
const UNMARKED: Note = { id: "n3", created: CREATED, target: { type: "video", start: 0, end: 10 }, marks: [] }
const HEARD: Note = { id: "n4", created: CREATED, target: { type: "audio", start: 0, end: 10 }, marks: [] }
const NOW = 7.25

test.each<[string, Size, Size, Box]>([
  ["a wider player shows bars beside the frame", { width: 400, height: 100 }, { width: 160, height: 80 }, { x: 100, y: 0, width: 200, height: 100 }],
  ["a taller player shows bars above and below it", { width: 200, height: 300 }, { width: 160, height: 80 }, { x: 0, y: 100, width: 200, height: 100 }],
  ["a player of the frame's shape shows no bars", { width: 320, height: 160 }, { width: 160, height: 80 }, { x: 0, y: 0, width: 320, height: 160 }],
  ["a player smaller than the frame shrinks it", { width: 80, height: 80 }, { width: 160, height: 80 }, { x: 0, y: 20, width: 80, height: 40 }],
  ["a frame of no size yet shows nowhere", { width: 320, height: 160 }, { width: 0, height: 0 }, { x: 0, y: 0, width: 0, height: 0 }]
])("%s", (_case, box, frame, shown) => {
  expect(contained(box, frame)).toEqual(shown)
})

test.each<[string, Marking, Stretch]>([
  ["a start and an end span the time between", { start: 1.5, end: 3 }, { start: 1.5, end: 3 }],
  ["an end set before the start spans the same time", { start: 3, end: 1.5 }, { start: 1.5, end: 3 }],
  ["a start alone is an instant", { start: 1.5 }, { start: 1.5, end: 1.5 }],
  ["an end alone is an instant", { end: 3 }, { start: 3, end: 3 }],
  ["neither is the instant shown now", {}, { start: NOW, end: NOW }]
])("%s", (_case, marking, stretch) => {
  expect(markedStretch(marking, NOW)).toEqual(stretch)
})

function sidecar(notes: Note[]): Sidecar {
  return { format: SIDECAR_FORMAT, version: SIDECAR_VERSION, source: { name: "demo.webm", sha256: "a".repeat(64), media: "video", width: 160, height: 80 }, notes }
}

function numbered(count: number, note: Note): Note[] {
  return Array.from({ length: count }, (_, index) => ({ ...note, id: `n${index + 1}` }))
}

test.each<[string, Sidecar | null, Mark[], string | null]>([
  ["a first note is taken", null, [BOX], null],
  ["a note is taken while the file has room", sidecar([INSTANT, SPAN]), [BOX], null],
  ["a note past the most notes a file takes is refused", sidecar(numbered(MAX_MARKS, UNMARKED)), [], NOTES_FULL],
  ["a note whose marks pass the most a file takes in all is refused", sidecar(numbered(MAX_MARKS - 1, INSTANT)), [BOX, BOX], MARKS_FULL]
])("%s", (_case, kept, marks, refusal) => {
  expect(noteRefusal(kept, marks)).toBe(refusal)
})

test.each<[Marking, string | null]>([
  [{}, null],
  [{ start: 1.24 }, "New note at 0:01.2"],
  [{ start: 63.5, end: 1.25 }, "New note at 0:01.3–1:03.5"]
])("a marking of %o reads %p", (marking, phrase) => {
  expect(markingPhrase(marking)).toBe(phrase)
})

test.each<[number, string[]]>([
  [1.94, []],
  [1.96, ["n1"]],
  [2.04, ["n1"]],
  [3.9, []],
  [4, ["n2"]],
  [6.04, ["n2"]],
  [6.2, []]
])("at %ps, the marks of %p show", (time, shown) => {
  expect(markedAt([INSTANT, SPAN, UNMARKED, HEARD], time).map((note) => note.id)).toEqual(shown)
})
