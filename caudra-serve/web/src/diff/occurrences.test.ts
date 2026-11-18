import { expect, test } from "bun:test"
import { EditorState } from "@codemirror/state"

import { findOccurrences } from "#web/workbench/occurrences"
import { rowRanges } from "./occurrences"

const categorize = EditorState.create().charCategorizer(0)

function row(html: string) {
  const element = document.createElement("div")
  element.innerHTML = html
  return element
}

test.each<[string, string, string, boolean, string[]]>([
  ["a match split across syntax tokens", `<span>let to</span><span>tal</span> = total;`, "total", true, ["total", "total"]],
  ["a move link is not the line's text", `call(total)<button>total</button>`, "total", true, ["total"]],
  ["a word inside a longer one is not a match", `totals total`, "total", true, ["total"]],
  ["a selection matches inside words", `totals total`, "total", false, ["total", "total"]],
])("%s", (_, html, text, wholeWord, expected) => {
  expect(rowRanges(row(html), doc => findOccurrences(doc, { text, wholeWord }, 0, doc.length, categorize))!.map(range => range.toString())).toEqual(expected)
})

test("more matches than the limit mark none", () => {
  expect(rowRanges(row("a a a"), doc => findOccurrences(doc, { text: "a", wholeWord: true }, 0, doc.length, categorize, 2))).toBeNull()
})
