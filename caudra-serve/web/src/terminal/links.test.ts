import { expect, test } from "bun:test"

import type { FileRef } from "@/terminal/file-links"
import { linkHandler, NEW_TAB, NO_OPENER } from "#web/terminal/links"

const WEB_PAGE = "https://caudra.ai/docs/serve/"
const PLAIN_WEB_PAGE = "http://localhost:4980/"
const FIRST_CELL = { start: { x: 1, y: 1 }, end: { x: 1, y: 1 } }

function activated(uri: string) {
  const opened: [string, string, string][] = []
  const files: FileRef[] = []
  linkHandler((url, target, features) => opened.push([url, target, features]), (file) => files.push(file)).activate(new MouseEvent("click"), uri, FIRST_CELL)
  return { opened, files }
}

test.each([WEB_PAGE, PLAIN_WEB_PAGE])("a web link %s opens in a new tab without an opener", (uri) => {
  expect(activated(uri)).toEqual({ opened: [[uri, NEW_TAB, NO_OPENER]], files: [] })
})

test.each([
  ["file:///home/me/a%20b.ts", "/home/me/a b.ts"],
  ["file://build-host/etc/hosts", "/etc/hosts"],
])("a file link %s opens the file %s as a tab", (uri, path) => {
  expect(activated(uri)).toEqual({ opened: [], files: [{ path }] })
})

test.each(["javascript:alert(1)", "data:text/html,hi", "not a url"])("a link %s that is no web page or file opens nothing", (uri) => {
  expect(activated(uri)).toEqual({ opened: [], files: [] })
})
