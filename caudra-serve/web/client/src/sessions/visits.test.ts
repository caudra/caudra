import { expect, test } from "bun:test"

import { readVisits, recordVisit } from "@/sessions/visits"

const NOW = 1_800_000_000_000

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
