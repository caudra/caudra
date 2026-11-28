import { afterEach, expect, spyOn, test } from "bun:test"
import { ensureSyntaxTree, syntaxTree } from "@codemirror/language"
import { EditorState } from "@codemirror/state"

import { typst } from "./typst"

const PARSE_TIMEOUT_MS = 5_000
const PLAIN = "Document"
const SAMPLE = [
  "/* A /* nested */ comment */",
  "#import \"@preview/cetz:0.2.0\": canvas",
  "#set text(size: 11pt, lang: \"en\")",
  "#show heading: it => [#it.body]",
  "",
  "= Introduction <intro>",
  "Some *bold* and _quiet_ text, see @intro and https://typst.app.",
  "- an item with `raw` in it",
  "/ Term: a description",
  "",
  "#let area(w, h) = w * h",
  "#let ok = true and not none",
  "$ sum_(i=1)^n x_i = \"total\" #area(1, 2) $",
  "```rust",
  "fn main() {}",
  "```",
  "#{",
  "  let y = 0x1F + 2.5em // the sum",
  "}",
].join("\n")

afterEach(() => {
  spyOn(console, "warn").mockRestore()
})

function nodeAt(doc: string, needle: string): string {
  const state = EditorState.create({ doc, extensions: typst() })
  ensureSyntaxTree(state, doc.length, PARSE_TIMEOUT_MS)
  const at = doc.indexOf(needle)
  expect(at).toBeGreaterThanOrEqual(0)
  return syntaxTree(state).resolveInner(at, 1).name
}

test("every style names a highlighting tag", () => {
  const warn = spyOn(console, "warn")
  nodeAt(SAMPLE, "fn")
  expect(warn).not.toHaveBeenCalled()
})

test.each<[string, string, string, string]>([
  ["a heading", "= Introduction\n", "Introduction", "heading"],
  ["strong text", "Some *bold* text", "bold", "strong"],
  ["emphasis", "a _quiet_ word", "quiet", "emphasis"],
  ["an underscore inside a word as text", "snake_case words", "case", PLAIN],
  ["strong text ending at a blank line", "*open\n\nnext", "next", PLAIN],
  ["a list marker", "- item", "-", "list"],
  ["a term marker", "/ Term: text", "/", "list"],
  ["an embedded keyword", "#let total = 1", "#let", "keyword"],
  ["the name a let binds", "#let total = 1", "total", "variableName.definition"],
  ["the function a let defines", "#let area(w, h) = w * h", "area", "variableName.function.definition"],
  ["a parameter", "#let area(w, h) = w * h", "h)", "variableName"],
  ["a call", "#figure(image(\"a.png\"))", "image", "variableName.function"],
  ["a string argument", "#figure(image(\"a.png\"))", "a.png", "string"],
  ["a named argument", "#set text(size: 11pt)", "size", "propertyName"],
  ["a length", "#set text(size: 11pt)", "11pt", "number"],
  ["a method call", "#xs.map(x => x)", "map", "propertyName.function"],
  ["a field", "#it.body", "body", "propertyName"],
  ["text after an embedded name", "#name is here", "is", PLAIN],
  ["text after an embedded statement's line", "#let x = 1\nplain words", "plain", PLAIN],
  ["markup in a content block", "#box[inner *b*]", "inner", PLAIN],
  ["strong text in a content block", "#box[inner *b*]", "b*", "strong"],
  ["a named argument on a later line", "#figure(\n  caption: [Cap],\n)\nafter", "caption", "propertyName"],
  ["markup after a call that spans lines", "#figure(\n  caption: [Cap],\n)\nafter", "after", PLAIN],
  ["a binding in a code block", "#{\n  let y = 2\n}", "y", "variableName.definition"],
  ["a keyword inside a show rule", "#show heading: set text(red)", "set", "keyword"],
  ["a boolean", "#let a = true", "true", "bool"],
  ["none", "#let a = none", "none", "null"],
  ["a word operator", "#let a = not b", "not", "operatorKeyword"],
  ["a comment-like string", "#let s = \"a // b\"", "b\"", "string"],
  ["a line comment", "text // note", "note", "lineComment"],
  ["a nested block comment", "/* a /* b */ still */ text", "still", "blockComment"],
  ["text after a nested block comment", "/* a /* b */ still */ text", "text", PLAIN],
  ["an escape", "\\#not code", "\\#", "escape"],
  ["text after an escape", "\\#not code", "not", PLAIN],
  ["a label", "= Intro <intro>", "<intro>", "labelName"],
  ["a reference", "see @intro.", "@intro", "link"],
  ["a link", "at https://typst.app now", "https", "url"],
  ["inline raw", "a `#let x` b", "let", "monospace"],
  ["a raw block", "```rust\nfn main() {}\n```\nafter", "fn", "monospace"],
  ["text after a raw block", "```rust\nfn main() {}\n```\nafter", "after", PLAIN],
  ["a math function", "$ sum_(i=1)^n x $", "sum", "variableName.standard"],
  ["a math variable", "$ sum_(i=1)^n x $", "x", "variableName"],
  ["code embedded in math", "$ #area(1, 2) $", "area", "variableName.function"],
  ["text after math", "$x$ then", "then", PLAIN],
])("highlights %s", (_, doc, needle, expected) => {
  expect(nodeAt(doc, needle)).toBe(expected)
})
