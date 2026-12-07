import { expect, test } from "bun:test"

import type { AppHealth } from "@/apps/api"
import { byHealth, needsAttention } from "@/apps/attention"

test.each<[AppHealth, boolean]>([
  ["failing", true],
  ["unknown", true],
  ["needs_connection", true],
  ["limited", true],
  ["paused", false],
  ["ok", false],
])("an app whose health is %p needs the user: %p", (health, needs) => {
  expect(needsAttention({ health })).toBe(needs)
})

test("apps sort the least healthy first and keep the server's order within one health", () => {
  const apps = [
    { name: "a", health: "ok" },
    { name: "b", health: "paused" },
    { name: "c", health: "failing" },
    { name: "d", health: "ok" },
    { name: "e", health: "needs_connection" },
  ] as const

  expect(byHealth(apps).map((app) => app.name)).toEqual(["c", "e", "b", "a", "d"])
})
