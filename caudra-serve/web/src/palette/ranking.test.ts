import { expect, test } from "bun:test"

import { rankSessions, readVisits, recordVisit } from "#web/palette/ranking"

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

test("visit frequency is bounded layout data and tolerates broken or unavailable storage", () => {
  let data = "broken"
  const storage = {
    getItem: () => data,
    setItem: (_key: string, value: string) => {
      data = value
    },
  }
  expect(readVisits(storage)).toEqual({})
  recordVisit(storage, "one", NOW)
  recordVisit(storage, "one", NOW + 1)
  expect(readVisits(storage)).toEqual({ one: { count: 2, last: NOW + 1 } })
  data = '{"one":{"count":"wrong","last":12},"two":{"count":2,"last":12}}'
  expect(readVisits(storage)).toEqual({ two: { count: 2, last: 12 } })
  for (let index = 0; index < 250; index++) recordVisit(storage, `session-${index}`, NOW + index)
  expect(Object.keys(readVisits(storage))).toHaveLength(200)
  expect(() =>
    recordVisit(
      {
        getItem: () => {
          throw new Error("disabled")
        },
        setItem: () => {
          throw new Error("disabled")
        },
      },
      "one"
    )
  ).not.toThrow()
})
