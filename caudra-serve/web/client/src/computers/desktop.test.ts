import { expect, test } from "bun:test"

import type { ClientMessage } from "@/browser/schema"
import { forDesktop, type DesktopClientMessage, type DesktopControl } from "@/computers/desktop"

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
