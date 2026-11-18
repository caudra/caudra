import { expect, test } from "bun:test"

import { serverTextSpans } from "#web/lib/server-text"

const LOGIN_REFUSED =
  "This sign-in link was used already or has expired. Run `caudra serve` for a fresh one.\n"
const UNPAIRED = "Run `caudra serve again.\n"

test("code spans lose their backticks and the message its newline", () => {
  expect(serverTextSpans(LOGIN_REFUSED)).toEqual([
    {
      text: "This sign-in link was used already or has expired. Run ",
      code: false,
    },
    { text: "caudra serve", code: true },
    { text: " for a fresh one.", code: false },
  ])
})

test("an unpaired backtick is dropped rather than shown", () => {
  expect(serverTextSpans(UNPAIRED)).toEqual([
    { text: "Run caudra serve again.", code: false },
  ])
})
