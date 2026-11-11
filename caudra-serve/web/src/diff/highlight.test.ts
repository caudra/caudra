import { expect, test } from "bun:test"
import { javascript } from "@codemirror/lang-javascript"
import { rust } from "@codemirror/lang-rust"
import type { LanguageSupport } from "@codemirror/language"
import { highlightTree } from "@lezer/highlight"

import { DARK_SYNTAX, LIGHT_SYNTAX, diffHighlight, diffLanguage } from "./highlight"

const SCRIPT = `export function area(width: number, shape: Shape) {\n  const scale = "px"\n  return width * this.size(scale, /a+/, true)\n}`
const RUST = `fn main() {\n  let count = 1;\n  println!("a");\n}`

/** The colour each token of `code` gets, by its text. */
function colours(support: LanguageSupport, code: string, dark: boolean) {
  const style = diffHighlight(dark)
  const rules = new Map<string, string>()
  for (const [, name, body] of style.module!.getRules().matchAll(/\.([^\s{,]+)\s*\{([^}]*)\}/g)) {
    const color = /color:\s*([^;]+)/.exec(body)?.[1].trim()
    if (color) rules.set(name, color)
  }
  const tokens = new Map<string, string>()
  highlightTree(diffLanguage(support).language.parser.parse(code), style, (from, to, classes) => {
    const color = classes.split(" ").map(name => rules.get(name)).find(Boolean)
    if (color) tokens.set(code.slice(from, to), color)
  })
  return tokens
}

test.each<[string, string]>([
  ["export", LIGHT_SYNTAX.keyword],
  ["function", LIGHT_SYNTAX.keyword],
  ["area", LIGHT_SYNTAX.entity],
  ["width", LIGHT_SYNTAX.variable],
  ["number", LIGHT_SYNTAX.entity],
  ["Shape", LIGHT_SYNTAX.entity],
  ["scale", LIGHT_SYNTAX.constant],
  ["\"px\"", LIGHT_SYNTAX.string],
  ["*", LIGHT_SYNTAX.keyword],
  ["this", LIGHT_SYNTAX.constant],
  ["size", LIGHT_SYNTAX.entity],
  ["/a+/", LIGHT_SYNTAX.regexp],
  ["true", LIGHT_SYNTAX.constant],
  [".", "inherit"],
])("script token %s takes the GitHub light colour", (token, color) => {
  expect(colours(javascript({ typescript: true }), SCRIPT, false).get(token)).toBe(color)
})

test.each<[string, string]>([
  ["\"px\"", DARK_SYNTAX.string],
  ["width", DARK_SYNTAX.variable],
  ["/a+/", DARK_SYNTAX.regexp],
])("script token %s takes the GitHub dark colour", (token, color) => {
  expect(colours(javascript({ typescript: true }), SCRIPT, true).get(token)).toBe(color)
})

test.each<[string, string | undefined]>([
  ["fn", LIGHT_SYNTAX.keyword],
  ["main", LIGHT_SYNTAX.entity],
  ["count", undefined],
  ["1", LIGHT_SYNTAX.constant],
  ["println", LIGHT_SYNTAX.entity],
])("rust token %s takes the GitHub light colour", (token, color) => {
  expect(colours(rust(), RUST, false).get(token)).toBe(color)
})
