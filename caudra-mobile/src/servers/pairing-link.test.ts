import { expect, test } from "bun:test"

import { NOT_A_LINK, NO_CODE, parsePairingLink } from "./pairing-link"

const CODE = "abc123"

test.each([
  ["a connect link", `https://quiet-otter.d.caudra.net/#code=${CODE}`, "https://quiet-otter.d.caudra.net"],
  ["a direct link with a port, pasted with spaces", `  http://192.168.1.20:22837/#code=${CODE}\n`, "http://192.168.1.20:22837"],
])("%s gives its origin and code", (_case, text, origin) => {
  expect(parsePairingLink(text)).toEqual({ origin, code: CODE })
})

test.each([
  ["text that is no link", "pair me", NOT_A_LINK],
  ["a link of another scheme", `ftp://example.com/#code=${CODE}`, NOT_A_LINK],
  ["a link without a code", "https://quiet-otter.d.caudra.net/", NO_CODE],
])("%s is refused", (_case, text, message) => {
  expect(() => parsePairingLink(text)).toThrow(message)
})
