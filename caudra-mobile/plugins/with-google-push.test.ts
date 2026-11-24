import { expect, test } from "bun:test"
import { applyGooglePush, PROPERTY } from "./with-google-push"

const OTHER = { type: "property", key: "android.useAndroidX", value: "true" }

test("prebuild writes the Google push property once, replacing an earlier value", () => {
  const off = applyGooglePush([OTHER, { type: "property", key: PROPERTY, value: "true" }], false)
  expect(off).toEqual([OTHER, { type: "property", key: PROPERTY, value: "false" }])
  expect(applyGooglePush(off, true)).toEqual([OTHER, { type: "property", key: PROPERTY, value: "true" }])
})
