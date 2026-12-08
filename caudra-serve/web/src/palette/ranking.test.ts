import { expect, test } from "bun:test"

import { rankSessions } from "#web/palette/ranking"

const NOW = 1_800_000_000_000
const ROWS = [
  { id: "old", title: "Old build", name: "Old build", cwd: "/app" },
  { id: "recent", title: "Recent build", name: "Recent build", cwd: "/app" },
  { id: "frequent", title: "Frequent build", name: "Frequent build", cwd: "/app" },
]

test("session ranking balances recency and frequency and preserves server order for ties", () => {
  expect(rankSessions(ROWS, "build", {}, NOW).map((row) => row.id)).toEqual([
    "old",
    "recent",
    "frequent",
  ])
  expect(
    rankSessions(
      ROWS,
      "build",
      { recent: { count: 1, last: NOW }, frequent: { count: 100, last: NOW } },
      NOW
    ).map((row) => row.id)
  ).toEqual(["frequent", "recent", "old"])
  expect(
    rankSessions(ROWS, "Old build", { frequent: { count: 100, last: NOW } }, NOW).map(
      (row) => row.id
    )
  ).toEqual(["old"])
  expect(rankSessions([{ ...ROWS[0]!, archivedAt: 12 }], "build", {}, NOW)).toEqual([])
})
