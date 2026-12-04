import { expect, test } from "bun:test"

import { DRAWING_LIMITS } from "@/drawing/limits"
import { TOO_LARGE } from "@/drawing/scene"
import { changeRefused } from "../drawing-words"
import { changedFrame, DeckRefusal } from "./change"

const FRAME = { id: "f", type: "frame", x: 0, y: 0, width: 100, height: 100 }
const FILE = { type: "excalidraw", version: 2, elements: [FRAME], appState: {}, files: {} }
const added = { id: "a", type: "rectangle", x: 0, y: 0, width: 10, height: 10, frameId: "f" }
const addBox = (text: string) => changedFrame(text, "f", (elements) => [...elements, added])

const CHANGED = { ...FILE, elements: [FRAME, added] }

test.each<[string, (value: object) => string]>([
  ["one line", (value) => JSON.stringify(value)],
  ["two spaces", (value) => JSON.stringify(value, null, 2)],
  ["a tab and a final line break", (value) => `${JSON.stringify(value, null, "\t")}\n`],
  ["Windows line breaks", (value) => JSON.stringify(value, null, 4).replaceAll("\n", "\r\n")],
])("a change keeps a file laid out on %s as it is", (_, layOut) => {
  expect(addBox(layOut(FILE))).toBe(layOut(CHANGED))
})

test("a change that would leave a drawing the viewer refuses to open is not made", () => {
  const heavy = "x".repeat(DRAWING_LIMITS.bytes)
  expect(() => changedFrame(JSON.stringify(FILE), "f", (elements) => [...elements, { ...added, customData: { heavy } }])).toThrow(changeRefused(TOO_LARGE))
})

test("a drawing this build only reads is not changed", () => {
  expect(() => addBox(JSON.stringify({ ...FILE, version: 1 }))).toThrow(DeckRefusal)
})
