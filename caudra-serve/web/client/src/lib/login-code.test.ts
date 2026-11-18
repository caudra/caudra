import { expect, test } from "bun:test"

import { loginCode } from "@/lib/login-code"

test.each([
  { hash: "#code=abc", code: "abc" },
  { hash: "#other=1&code=abc", code: "abc" },
  { hash: "#code=", code: "" },
  { hash: "", code: null },
  { hash: "#other=1", code: null },
])("a sign-in link's fragment names its code: $hash", ({ hash, code }) => {
  expect(loginCode(hash)).toBe(code)
})
