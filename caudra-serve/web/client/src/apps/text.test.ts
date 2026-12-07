import { expect, test } from "bun:test"

import { durationText, needsIntegrations, reasonText, relativeTime, scheduleText, SESSION_SERVICE } from "@/apps/text"

const NOW = 1_700_000_000_000
const MINUTE_MS = 60_000

test.each([
  ["* * * * *", null, "Every minute"],
  ["*/10 * * * *", "Europe/Berlin", "Every 10 minutes, Europe/Berlin"],
  ["15 * * * *", null, "Every hour at :15"],
  ["0 */6 * * *", null, "Every 6 hours at :00"],
  ["0 9 * * *", "UTC", "Every day at 09:00, UTC"],
  ["30 8 * * 1-5", null, "Weekdays at 08:30"],
  ["0 9 * * 1", null, "Every Monday at 09:00"],
  ["0 9 * * 1,5", null, "Monday and Friday at 09:00"],
  ["0 9 1 * *", null, "Day 1 of every month at 09:00"],
  ["0 9 1 1 *", null, "Cron 0 9 1 1 *"],
  ["not cron", null, "Cron not cron"],
])("%s in %p reads %p", (cron, zone, text) => {
  expect(scheduleText(cron, zone)).toBe(text)
})

test.each([
  [NOW - 3 * MINUTE_MS, "3 minutes ago"],
  [NOW + 5 * MINUTE_MS, "in 5 minutes"],
  [NOW, "now"],
])("%p from now reads %p", (at, text) => {
  expect(relativeTime(at, NOW)).toBe(text)
})

test.each([
  [340, "340 ms"],
  [4_200, "4.2 s"],
  [185_000, "3 min 5 s"],
])("%p ms reads %p", (ms, text) => {
  expect(durationText(ms)).toBe(text)
})

test("a removed connection says what to connect and sends the user to Integrations", () => {
  const reason = { kind: "connection_gone", role: "tracker", service: "jira", connection: "jira-1", label: "alice on acme" } as const
  expect(reasonText(reason).title).toBe("Role tracker uses alice on acme, which was removed")
  expect(needsIntegrations(reason)).toBe(true)
})

test("a message target without a session is fixed by the agent, not on Integrations", () => {
  expect(needsIntegrations({ kind: "unbound", role: "standup", service: SESSION_SERVICE })).toBe(false)
})
