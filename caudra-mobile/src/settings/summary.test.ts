import { expect, test } from "bun:test"

import { CHOOSE_PUSH_SERVICE, choicesSummary, CONNECTED, FULL_SCREEN, FULL_SCREEN_OFF, NO_PUSH_SERVICE, NOT_CONNECTED, phonePushSummary, PUSH_ALLOWED, PUSH_BLOCKED, PUSH_UNAVAILABLE, SCREEN_STAYS_ON, SERVER_PUSH, serverPushSummary, serverSummary } from "~/settings/summary"

const NTFY = { name: "ntfy", saved: true }
const GOOGLE = { name: "Google", saved: false }
const ROUTE = "LAN"

test("a screen summary lists the choices that are on, and says full screen is off when none is", () => {
  expect(choicesSummary([FULL_SCREEN, false, SCREEN_STAYS_ON])).toBe(`${FULL_SCREEN} · ${SCREEN_STAYS_ON}`)
  expect(choicesSummary([false, false])).toBe(FULL_SCREEN_OFF)
})

test.each([
  [{ supported: false, allowed: true, channels: [NTFY] }, PUSH_UNAVAILABLE, "muted"],
  [{ supported: true, allowed: false, channels: [NTFY] }, PUSH_BLOCKED, "warning"],
  [{ supported: true, allowed: true, channels: [] }, NO_PUSH_SERVICE, "warning"],
  [{ supported: true, allowed: true, channels: [{ ...NTFY, saved: false }, GOOGLE] }, CHOOSE_PUSH_SERVICE, "warning"],
  [{ supported: true, allowed: true, channels: [GOOGLE, NTFY] }, `${PUSH_ALLOWED} · ntfy`, "muted"],
  [{ supported: true, allowed: true, channels: null }, PUSH_ALLOWED, "muted"],
] as const)("the phone's push summary for %o reads %s", (push, text, tone) => {
  expect(phonePushSummary(push)).toEqual({ text, tone })
})

test.each([
  [{ supported: true, allowed: false, enabled: false, status: "off" }, SERVER_PUSH.off],
  [{ supported: true, allowed: false, enabled: true, status: "on" }, SERVER_PUSH.blocked],
  [{ supported: true, allowed: true, enabled: true, status: "on" }, SERVER_PUSH.on],
  [{ supported: true, allowed: true, enabled: true, status: "starting" }, SERVER_PUSH.starting],
  [{ supported: true, allowed: true, enabled: true, status: "unavailable" }, SERVER_PUSH.failed],
  [{ supported: true, allowed: true, enabled: true, status: "error" }, SERVER_PUSH.failed],
] as const)("a server's push summary for %o", (push, summary) => {
  expect(serverPushSummary(push)).toEqual(summary)
})

test("a phone without push says nothing of a server's notifications", () => {
  expect(serverPushSummary({ supported: false, allowed: true, enabled: true, status: "on" })).toBeNull()
  expect(serverSummary(true, ROUTE, null)).toEqual({ text: ROUTE, tone: "muted" })
})

test("a server's line names its route once reached, and takes the warning of its notifications", () => {
  expect(serverSummary(true, null, SERVER_PUSH.on)).toEqual({ text: `${CONNECTED} · ${SERVER_PUSH.on.text}`, tone: "muted" })
  expect(serverSummary(false, ROUTE, SERVER_PUSH.failed)).toEqual({ text: `${NOT_CONNECTED} · ${SERVER_PUSH.failed.text}`, tone: "warning" })
})
