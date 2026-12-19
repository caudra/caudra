import { afterEach, expect, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { ClientMessage, Driving } from "@/browser/schema"
import { stripState, type DesktopControl, type DesktopRun } from "@/computers/desktop"
import { capturedText, DISMISS, HAND_BACK, HAND_BACK_MORE, KEEP_WATCHING, OWNER_CHIP, RELEASE_KEYBOARD, STEER_MORE, TAKE_OVER } from "@/computers/text"
import { STOP_WAITING } from "#web/browser/hold"
import { CompactStrip, ControlStrip, OwnershipAction, type StripProps } from "./desktop-strip"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const OFFLINE = "The desktop is reconnecting."
const FAILED = "the desktop stopped answering"
const HOLD = { id: 4, session: "s1", title: "Fix the login", reason: null, since: 0 }
const AGENTS: DesktopControl = { owner: "agent", generation: 3, hold: null }
const USERS: DesktopControl = { owner: "user", generation: 3, hold: null }
const HELD: DesktopControl = { ...USERS, hold: HOLD }
const FREE: DesktopControl = { owner: "unclaimed", generation: 3, hold: null }
const DRIVEN: Driving = { run: "crn_1", goal: "Sign in", paused: false, waiting: null }
const RUN: DesktopRun = { driving: DRIVEN, step: null }
const NAME = "dev-box"
const CAPTURE = { name: NAME, locked: false }
/** The sheet's own close control, which reads as this to screen readers. */
const CLOSE = "Close"
const mounted: Root[] = []
const sent: ClientMessage[] = []
const calls: string[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  sent.length = 0
  calls.length = 0
})

async function render(node: ReactNode) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(node))
}

function props(
  control: DesktopControl | null,
  { error = null, ignored = false, captured = false, run = null, unavailable = null }: { error?: string | null; ignored?: boolean; captured?: boolean; run?: DesktopRun | null; unavailable?: string | null } = {},
): StripProps {
  return {
    state: stripState({ error, control, ignored, capture: captured ? CAPTURE : null, run }),
    control,
    send: (message) => void sent.push(message),
    unavailable,
    takeOver: () => void calls.push(TAKE_OVER),
    keepWatching: () => void calls.push(KEEP_WATCHING),
    dismissError: () => void calls.push(DISMISS),
    release: () => void calls.push(RELEASE_KEYBOARD),
  }
}

const buttons = () => [...document.querySelectorAll("button")].map((button) => button.getAttribute("aria-label") ?? button.textContent)
const button = (label: string) => [...document.querySelectorAll("button")].find((item) => (item.getAttribute("aria-label") ?? item.textContent) === label)!
const press = (label: string) => act(async () => button(label).click())
const strip = () => document.querySelector<HTMLElement>('[data-testid="desktop-strip"]')!

test.each<[string, StripProps, string[]]>([
  ["the agent's run offers its controls and Take over", props(AGENTS, { run: RUN }), ["Pause", "Step", "End", STEER_MORE, TAKE_OVER]],
  ["a waiting run offers Resume and Take over", props(AGENTS, { run: { driving: { ...DRIVEN, paused: true, waiting: FAILED }, step: null } }), ["Resume", TAKE_OVER]],
  ["the agent's desktop with no run offers Take over", props(AGENTS), [TAKE_OVER]],
  ["a free desktop offers nothing, as a click takes it", props(FREE), []],
  ["the user's desktop offers Hand back", props(USERS), [HAND_BACK]],
  ["a held desktop asks for a note and offers stopping the agent", props(HELD), [HAND_BACK_MORE, STOP_WAITING]],
  ["ignored input offers Take over and Keep watching", props(AGENTS, { ignored: true }), [TAKE_OVER, KEEP_WATCHING]],
  ["a captured keyboard offers Release and Hand back", props(USERS, { captured: true, run: RUN }), [RELEASE_KEYBOARD, HAND_BACK]],
  ["an error offers dismissing it", props(USERS, { error: FAILED }), [DISMISS]],
])("%s", async (_, shown, actions) => {
  await render(<ControlStrip {...shown} />)
  expect(buttons()).toEqual(actions)
})

test("the strip names who controls the desktop and keeps its text in one status region", async () => {
  await render(<ControlStrip {...props(AGENTS, { run: RUN })} />)
  const status = document.querySelectorAll('[role="status"]')
  expect(status).toHaveLength(1)
  expect(document.querySelector('[data-testid="desktop-owner"]')!.textContent).toBe(OWNER_CHIP.agent)
  expect(status[0]!.textContent).toContain(DRIVEN.goal)
})

test("an error is an alert in the danger tone, and Dismiss clears it", async () => {
  await render(<ControlStrip {...props(USERS, { error: FAILED })} />)
  await press(DISMISS)
  expect([strip().dataset.tone, document.querySelector('[role="alert"]')!.textContent]).toEqual(["danger", `${OWNER_CHIP.user}${FAILED}`])
  expect(calls).toEqual([DISMISS])
})

test("ignored input takes over or keeps watching, and sends nothing itself", async () => {
  await render(<ControlStrip {...props(AGENTS, { ignored: true })} />)
  await press(TAKE_OVER)
  await press(KEEP_WATCHING)
  expect(calls).toEqual([TAKE_OVER, KEEP_WATCHING])
  expect(sent).toEqual([])
})

test("a captured keyboard says where keys go, and Release lets it go without sending anything", async () => {
  await render(<ControlStrip {...props(USERS, { captured: true })} />)
  await press(RELEASE_KEYBOARD)
  expect([document.querySelector('[role="status"]')!.textContent, calls, sent]).toEqual([`${OWNER_CHIP.user}${capturedText(NAME, false)}`, [RELEASE_KEYBOARD], []])
})

test("the narrow strip's sheet has one close control beside its actions", async () => {
  await render(<CompactStrip {...props(USERS)} />)
  await act(async () => strip().click())
  expect([...document.querySelectorAll('[role="dialog"] button:not([hidden])')].map((item) => item.textContent)).toEqual([HAND_BACK, CLOSE])
})

test("the run's End and the user's Hand back go to the desktop", async () => {
  await render(<ControlStrip {...props(AGENTS, { run: RUN })} />)
  await press("End")
  await render(<ControlStrip {...props(USERS)} />)
  await press(HAND_BACK)
  expect(sent).toEqual([{ type: "endRun" }, { type: "handBack" }])
})

test("a strip whose desktop is not ready sends nothing", async () => {
  await render(<ControlStrip {...props(USERS, { unavailable: OFFLINE })} />)
  await press(HAND_BACK)
  expect(sent).toEqual([])
})

test.each<[string, DesktopControl | null, string | null]>([
  ["the agent's desktop", AGENTS, TAKE_OVER],
  ["the user's desktop", USERS, HAND_BACK],
  ["a held desktop, whose note the sheet asks for", HELD, null],
  ["a free desktop", FREE, null],
])("a narrow header keeps the ownership action of %s", async (_, control, label) => {
  await render(<OwnershipAction {...props(control)} />)
  expect(buttons()).toEqual(label ? [label] : [])
})
