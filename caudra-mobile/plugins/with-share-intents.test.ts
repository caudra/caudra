import { expect, test } from "bun:test"
import { addShareFilters } from "./with-share-intents"

const VIEW_FILTER = { action: [{ $: { "android:name": "android.intent.action.VIEW" } }], data: [{ $: { "android:scheme": "caudra" } }] }

function manifest() {
  return {
    manifest: {
      $: {},
      application: [{
        $: { "android:name": ".MainApplication" },
        activity: [{ $: { "android:name": ".MainActivity" }, "intent-filter": [structuredClone(VIEW_FILTER)] }],
      }],
    },
  }
}

function filters(result: ReturnType<typeof manifest>) {
  return result.manifest.application[0]!.activity[0]!["intent-filter"]
}

test("the main activity takes shares of text, images, PDFs and JSON, one or several at once", () => {
  const shared = filters(addShareFilters(manifest()))

  expect(shared[0]).toEqual(VIEW_FILTER)
  expect(shared.slice(1).map((filter) => filter.action[0]!.$["android:name"])).toEqual(["android.intent.action.SEND", "android.intent.action.SEND_MULTIPLE"])
  expect(shared[1]!.data.map((data) => data.$["android:mimeType"])).toEqual(["text/*", "image/*", "application/pdf", "application/json"])
})

test("prebuilding again keeps one filter per action", () => {
  expect(filters(addShareFilters(addShareFilters(manifest())))).toHaveLength(3)
})
