import { expect, test } from "bun:test"

import { systemBars } from "./system-bars"

function source(type: string, visible: boolean): string {
  return `        InsetsSource id=19610000 type=${type} frame=[0,0][1080,136] visible=${visible} flags= sideHint=TOP boundingRects=null`
}

function control(type: string, visible: boolean): string {
  return `        mSource=InsetsSource id=19610000 type=${type} frame=[0,0][1080,136] visible=${visible} flags= sideHint=TOP boundingRects=null`
}

test("reads each bar from the display's insets state, not from a window's control", () => {
  const dump = [control("statusBars", true), source("statusBars", false), source("navigationBars", true), control("navigationBars", false)].join("\n")
  expect(systemBars(dump)).toEqual({ status: false, navigation: true })
})

test.each([
  ["", null],
  [source("statusBars", true), null],
])("a dump without both bars reads as none (%#)", (dump, expected) => {
  expect(systemBars(dump)).toEqual(expected)
})
