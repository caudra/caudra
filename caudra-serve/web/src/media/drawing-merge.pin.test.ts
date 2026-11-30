import { expect, test } from "bun:test"
import { resolve } from "node:path"

import { agentChanges, mergedElements, versionsOf } from "./drawing-merge"

/** The pinned package itself, by its path, past the stand-in the other tests load in its place. */
const PIN = resolve(import.meta.dirname, "../../node_modules/@excalidraw/excalidraw/dist/dev/index.js")
const BOX = { id: "box", type: "rectangle", x: 0, y: 0, width: 100, height: 60, version: 1, versionNonce: 1, boundElements: [{ id: "arrow", type: "arrow" }] }
const NOTE = { id: "note", type: "rectangle", x: 0, y: 200, width: 100, height: 60, version: 1, versionNonce: 2 }
/** An arrow the person drew from the box, which the agent's version never held. */
const ARROW = {
  id: "arrow",
  type: "arrow",
  x: 100,
  y: 30,
  width: 100,
  height: 0,
  version: 1,
  versionNonce: 3,
  points: [
    [0, 0],
    [100, 0],
  ],
  startBinding: { elementId: BOX.id, mode: "orbit", fixedPoint: [1, 0.5] },
  endBinding: null,
}

function file(elements: object[]): string {
  return JSON.stringify({ type: "excalidraw", version: 2, source: "test", elements, appState: {}, files: {} })
}

test("an arrow of the person's bound to a shape the agent deleted lets go of it, so the saved file names no element it lacks", async () => {
  const pin: typeof import("@excalidraw/excalidraw") = await import(PIN)
  const appState = pin.restoreAppState(null, null) as Parameters<typeof mergedElements>[5]
  const local = pin.restoreElements([BOX, NOTE, ARROW] as never, null)
  const agentElements = [NOTE]
  const theirs = pin.restoreElements(agentElements as never, null)

  const merged = mergedElements(pin, local, theirs, agentChanges(file([BOX, NOTE]), agentElements), versionsOf(local), appState)
  const saved = JSON.parse(pin.serializeAsJSON(pin.getNonDeletedElements(merged), appState, {}, "local")) as { elements: { id: string }[] }
  const reopened = pin.restoreElements(saved.elements as never, null, { repairBindings: true })

  expect(saved.elements.map(({ id }) => id).sort()).toEqual([ARROW.id, NOTE.id])
  expect(JSON.stringify(saved.elements)).not.toContain(JSON.stringify(BOX.id))
  expect(reopened.find(({ id }) => id === ARROW.id)).toMatchObject({ startBinding: null })
})
