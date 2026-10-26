import { expect, test } from "bun:test"

import { NEW_TAB, NO_OPENER, webLinkHandler } from "@/terminal/links"

const WEB_PAGE = "https://caudra.ai/docs/serve/"
const PLAIN_WEB_PAGE = "http://localhost:4980/"
const FIRST_CELL = { start: { x: 1, y: 1 }, end: { x: 1, y: 1 } }

function activated(uri: string): [string, string, string][] {
  const opened: [string, string, string][] = []
  webLinkHandler((url, target, features) => opened.push([url, target, features])).activate(new MouseEvent("click"), uri, FIRST_CELL)
  return opened
}

test.each([WEB_PAGE, PLAIN_WEB_PAGE])("a web link %s opens in a new tab without an opener", (uri) => {
  expect(activated(uri)).toEqual([[uri, NEW_TAB, NO_OPENER]])
})

test.each(["javascript:alert(1)", "file:///etc/passwd", "data:text/html,hi", "not a url"])(
  "a link %s that is no web page opens nothing",
  (uri) => {
    expect(activated(uri)).toEqual([])
  }
)
