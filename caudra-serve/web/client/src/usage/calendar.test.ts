import { expect, test } from "bun:test"

import { startOf, stepStarts } from "@/usage/calendar"

const HOUR = 3600
const DAY = 86_400
const LIMIT = 1000
const SANTIAGO = "America/Santiago"
const BERLIN = "Europe/Berlin"
const at = (iso: string) => Date.parse(iso) / 1000

test("a day whose midnight a spring forward skips starts at the first instant after the gap", () => {
  const skipped = at("2026-09-06T04:00:00Z")

  expect(startOf("day", at("2026-09-06T15:00:00Z"), SANTIAGO)).toBe(skipped)
  expect(stepStarts("day", at("2026-09-05T12:00:00Z"), at("2026-09-08T12:00:00Z"), SANTIAGO, LIMIT)).toEqual([
    at("2026-09-05T04:00:00Z"),
    skipped,
    at("2026-09-07T03:00:00Z"),
    at("2026-09-08T03:00:00Z"),
  ])
})

test("weeks and months that start at a skipped midnight still step forward", () => {
  expect(stepStarts("week", at("2026-08-20T12:00:00Z"), at("2026-09-20T12:00:00Z"), SANTIAGO, LIMIT)).toHaveLength(5)
  expect(stepStarts("month", at("2026-01-15T12:00:00Z"), at("2026-12-15T12:00:00Z"), SANTIAGO, LIMIT)).toHaveLength(12)
})

test("the hour a fall back repeats is two buckets, and its day is 25 hours long", () => {
  const day = startOf("day", at("2026-10-25T12:00:00Z"), BERLIN)
  const next = at("2026-10-25T23:00:00Z")

  expect(day).toBe(at("2026-10-24T22:00:00Z"))
  expect(stepStarts("hour", day, next, BERLIN, LIMIT)).toHaveLength(25)
  expect(stepStarts("day", day, next + HOUR, BERLIN, LIMIT)).toEqual([day, next])
})

test("a day a fall back at midnight lengthens starts once", () => {
  expect(startOf("day", at("2026-04-05T12:00:00Z"), SANTIAGO)).toBe(at("2026-04-05T04:00:00Z"))
  expect(startOf("day", at("2026-04-04T12:00:00Z"), SANTIAGO)).toBe(at("2026-04-04T03:00:00Z"))
})

test("Berlin days start at local midnight on both sides of the spring forward", () => {
  expect(stepStarts("day", at("2026-03-28T12:00:00Z"), at("2026-03-30T12:00:00Z"), BERLIN, LIMIT)).toEqual([
    at("2026-03-27T23:00:00Z"),
    at("2026-03-28T23:00:00Z"),
    at("2026-03-29T22:00:00Z"),
  ])
})

test("at most the latest `limit` steps are kept", () => {
  const to = at("2026-03-30T00:00:00Z")

  expect(stepStarts("day", to - 10 * DAY, to, "UTC", 3)).toEqual([to - 3 * DAY, to - 2 * DAY, to - DAY])
})
