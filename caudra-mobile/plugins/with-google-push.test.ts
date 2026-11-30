import { expect, test } from "bun:test"
import { applyGoogleManifest, applyGooglePush, PROPERTY, RECEIVER } from "./with-google-push"

const OTHER = { type: "property", key: "android.useAndroidX", value: "true" }
const RECEIVE = "com.google.android.c2dm.permission.RECEIVE"
const INTERNET = { $: { "android:name": "android.permission.INTERNET" } }

function manifest() {
  return { manifest: { $: {}, "uses-permission": [INTERNET], application: [{ $: { "android:name": ".MainApplication" } }] } }
}

function names(items: { $: Record<string, string> }[] | undefined) {
  return (items ?? []).map((item) => item.$["android:name"])
}

test("only a Google push build declares the c2dm permission and the registration receiver, once", () => {
  const on = applyGoogleManifest(applyGoogleManifest(manifest(), true), true)
  expect(names(on.manifest["uses-permission"])).toEqual([INTERNET.$["android:name"], RECEIVE])
  expect(names(on.manifest.application[0].receiver)).toEqual([RECEIVER])
  const off = applyGoogleManifest(on, false)
  expect(names(off.manifest["uses-permission"])).toEqual([INTERNET.$["android:name"]])
  expect(names(off.manifest.application[0].receiver)).toEqual([])
})

test("prebuild writes the Google push property once, replacing an earlier value", () => {
  const off = applyGooglePush([OTHER, { type: "property", key: PROPERTY, value: "true" }], false)
  expect(off).toEqual([OTHER, { type: "property", key: PROPERTY, value: "false" }])
  expect(applyGooglePush(off, true)).toEqual([OTHER, { type: "property", key: PROPERTY, value: "true" }])
})
