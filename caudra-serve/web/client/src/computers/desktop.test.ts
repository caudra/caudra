import { expect, test } from "bun:test"

import type { ClientMessage } from "@/browser/schema"
import { forDesktop, guestCursorCss, type DesktopClientMessage, type DesktopControl, type GuestCursor } from "@/computers/desktop"

const HOLD = { id: 4, session: "s1", title: "Fix the login", reason: "sign in", since: 0 }
const HELD: DesktopControl = { owner: "user", generation: 7, hold: HOLD }
const TAKEN: DesktopControl = { owner: "user", generation: 8, hold: null }
const NOTE = "signed in"

test.each<[string, ClientMessage, DesktopControl | null, DesktopClientMessage | null]>([
  ["a hand-back names the generation the user was shown", { type: "handBack", note: NOTE }, TAKEN, { type: "handBack", generation: 8, note: NOTE }],
  ["a stop names the hold the user saw", { type: "stopWaiting" }, HELD, { type: "stopWaiting", hold: 4 }],
  ["a stop with no hold shown sends nothing", { type: "stopWaiting" }, TAKEN, null],
  ["a hand-back before any control sends nothing", { type: "handBack", note: NOTE }, null, null],
  ["other input passes as it is", { type: "takeControl" }, HELD, { type: "takeControl" }],
])("%s", (_, message, control, expected) => {
  expect(forDesktop(message, control)).toEqual(expected)
})

const POINTER_PNG = "iVBORw0KGgo="

test.each<[string, GuestCursor | null, string | null]>([
  ["the guest's pointer draws at its hotspot", { png: POINTER_PNG, x: 3, y: 5 }, `url("data:image/png;base64,${POINTER_PNG}") 3 5, default`],
  ["a guest that draws no pointer leaves the canvas its own", { png: null, x: 0, y: 0 }, null],
  ["no word of the pointer yet leaves the canvas its own", null, null],
])("%s", (_, cursor, expected) => {
  expect(guestCursorCss(cursor)).toBe(expected)
})
