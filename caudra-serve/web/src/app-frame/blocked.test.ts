import { expect, test } from "bun:test"

import { FORM_BLOCKED, violation } from "./blocked"

const FRAME_URL = "http://127.0.0.1:4000/apps/frame/ticket"
const REMOTE_URL = "https://example.com/data.json"

test("a form that submits to a URL says to handle onSubmit", () => {
  expect(violation({ effectiveDirective: "form-action", blockedURI: FRAME_URL })).toBe(FORM_BLOCKED)
})

test.each([
  ["connect-src", REMOTE_URL],
  ["img-src", REMOTE_URL],
])("a %s refusal names what it blocked", (effectiveDirective, blockedURI) => {
  expect(violation({ effectiveDirective, blockedURI })).toContain(blockedURI)
})
