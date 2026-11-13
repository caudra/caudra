import { expect, test } from "bun:test"
import { ensureSyntaxTree, foldable, syntaxTree } from "@codemirror/language"
import { EditorState } from "@codemirror/state"

import { astro } from "./astro"

const PARSE_TIMEOUT_MS = 5_000
const FRONTMATTER = "---\nconst x: number = 1\n---\n<p>hi</p>\n"
const LATE_FENCE = "\n---\nconst x = 1\n---\n"
const HEADING = "<h1>{title}</h1>\n"
const TWO_EXPRESSIONS = "<p>{a} and {b}</p>\n"
const ATTRIBUTE = "<a href={url}>x</a>\n"
const STYLE = "<style>.a { color: red }</style>\n"
const SCRIPT = "<script>\ninterface Point { x: number }\n</script>\n"
const COMPONENT = "<Card />\n<p>after</p>\n"
const UNCLOSED = "---\nconst x = 1\n"
const WRAPPING = "<ul>{items.map(item => <li>{item}</li>)}</ul>\n"
const FOLDED = "---\nconst x = 1\nconst y = 2\n---\n<p/>\n"

function parsed(doc: string): EditorState {
  const state = EditorState.create({ doc, extensions: astro() })
  ensureSyntaxTree(state, doc.length, PARSE_TIMEOUT_MS)
  return state
}

test.each<[string, string, string, string[]]>([
  ["frontmatter as TypeScript", FRONTMATTER, "number", ["TypeName", "TypeAnnotation", "VariableDeclaration", "Script", "Frontmatter"]],
  ["a fence after the first line as template text", LATE_FENCE, "const", ["Text", "Document"]],
  ["a tag name", HEADING, "h1", ["TagName", "OpenTag", "Element", "Document"]],
  ["a name in a text expression", HEADING, "title", ["VariableName", "ExpressionStatement", "Block", "Script", "Text", "Element", "Document"]],
  ["the second of two expressions on its own", TWO_EXPRESSIONS, "b}", ["VariableName", "ExpressionStatement", "Block", "Script", "Text", "Element", "Document"]],
  ["a name in an attribute expression", ATTRIBUTE, "url",
    ["VariableName", "ExpressionStatement", "Block", "Script", "UnquotedAttributeValue", "Attribute", "OpenTag", "Element", "Document"]],
  ["a style as CSS", STYLE, "color", ["PropertyName", "Declaration", "Block", "RuleSet", "StyleSheet", "Element", "Document"]],
  ["an untyped script as TypeScript", SCRIPT, "Point", ["TypeDefinition", "InterfaceDeclaration", "Script", "Element", "Document"]],
  ["a self-closed component leaving its sibling outside", COMPONENT, "after", ["Text", "Element", "Document"]],
  ["an unclosed frontmatter to the end", UNCLOSED, "x", ["VariableDefinition", "VariableDeclaration", "Script", "Frontmatter"]],
  ["an expression wrapping tags as text", WRAPPING, "map", ["Text", "Element", "Document"]],
])("parses %s", (_, doc, needle, expected) => {
  const names: string[] = []
  for (let node = syntaxTree(parsed(doc)).resolveInner(doc.indexOf(needle), 1); node.parent; node = node.parent) names.push(node.name)
  expect(names).toEqual(expected)
})

test("an edit that breaks the opening fence turns the frontmatter into template text", () => {
  const state = parsed(FRONTMATTER).update({ changes: { from: 0, insert: "x" } }).state
  ensureSyntaxTree(state, state.doc.length, PARSE_TIMEOUT_MS)
  expect(syntaxTree(state).resolveInner(state.doc.toString().indexOf("number"), 1).name).toBe("Text")
})

test("the frontmatter folds between its fences", () => {
  const state = parsed(FOLDED)
  expect(foldable(state, 0, state.doc.line(1).to)).toEqual({ from: state.doc.line(1).to, to: state.doc.line(4).from })
})
