import { expect, test } from "bun:test"
import { codeFolding, ensureSyntaxTree, foldable, foldEffect } from "@codemirror/language"
import { css } from "@codemirror/lang-css"
import { javascript } from "@codemirror/lang-javascript"
import { json } from "@codemirror/lang-json"
import { markdown } from "@codemirror/lang-markdown"
import { python } from "@codemirror/lang-python"
import { rust } from "@codemirror/lang-rust"
import { EditorState, type Extension } from "@codemirror/state"

import { language as languageFor } from "./language"
import { foldedAway, maxStickyLines, scopes, stickyLayout, type Placement, type Scope } from "./sticky-scroll"

const PARSE_TIMEOUT_MS = 5_000
const LINE_HEIGHT = 10
const NESTED_RUST = "mod outer {\n    impl Thing {\n        fn method(&self) {\n            work();\n        }\n    }\n}\nfn one() {}\n"
const TYPST_SECTIONS = "= One\n\n== Two\ntext\n=== Three\ntext\n== Four\ntext\n"
const NESTED_TYPST = "#let outer(x) = {\n  let inner(y) = {\n    y + 1\n  }\n  inner(x)\n}\ntext\n"
const TYPST_CALLS = "#cvEntry(\n  title: [A],\n  description: list(\n    [one],\n    [two],\n  ),\n)\n#cvEntry(title: [B])\n"
const LATEX_SECTIONS = "\\documentclass{article}\n\\begin{document}\n\\part{P}\n\\chapter{C}\n\\section{One}\ntext\n\\subsection*{Sub}\ntext\n"
  + "\\subsubsection{Deep}\n\\paragraph{Para}\n\\subparagraph{Sp}\ntext\n\\section{Two}\ntext\n\\end{document}\n"
const LATEX_ENVIRONMENTS = "\\begin{figure}\n  \\centering\n  \\begin{tabular}{ll}\n    a & b \\\\\n  \\end{tabular}\n  \\caption{x}\n\\end{figure}\n"
  + "\\begin{center}x\\end{center}\n\\begin{itemize}\\item a\n\\end{itemize} done\n"
const NESTED: Scope[] = [{ line: 1, end: 30, depth: 0 }, { line: 2, end: 20, depth: 1 }, { line: 3, end: 10, depth: 2 }]

function parsed(doc: string, language: Extension): EditorState {
  const state = EditorState.create({ doc, extensions: language })
  ensureSyntaxTree(state, state.doc.length, PARSE_TIMEOUT_MS)
  return state
}

async function loaded(path: string): Promise<Extension> {
  const support = await languageFor(path)
  if (!support) throw new Error(`no language for ${path}`)
  return support
}

const TYPST = await loaded("main.typ")
const LATEX = await loaded("main.tex")

function lineRange(state: EditorState, first: number, last: number): [number, number] {
  return [state.doc.line(first).from, state.doc.line(last).to]
}

test.each<[string, string, Extension, Scope[]]>([
  ["nested rust items, leaving out a one-line function", NESTED_RUST, rust(),
    [{ line: 1, end: 6, depth: 0 }, { line: 2, end: 5, depth: 1 }, { line: 3, end: 4, depth: 2 }]],
  ["a typescript class method, a const arrow function and an interface, but not a plain object",
    "export class Shape {\n  area(): number {\n    return 1\n  }\n}\nconst handler = () => {\n  run()\n}\ninterface Point {\n  x: number\n}\nconst plain = {\n  a: 1,\n}\n",
    javascript({ typescript: true }),
    [{ line: 1, end: 4, depth: 0 }, { line: 2, end: 3, depth: 1 }, { line: 6, end: 7, depth: 0 }, { line: 9, end: 10, depth: 0 }]],
  ["an object method passed to a call", "view({ handle(event) {\n    run(event)\n  },\n})\n", javascript(),
    [{ line: 1, end: 2, depth: 0 }]],
  ["a decorated python method pinned on its def line", "class Shape:\n    @cached\n    def area(self):\n        return 1\n", python(),
    [{ line: 1, end: 4, depth: 0 }, { line: 3, end: 4, depth: 1 }]],
  ["a css rule inside a media query", "@media (min-width: 1px) {\n  .a {\n    color: red;\n  }\n}\n", css(),
    [{ line: 1, end: 4, depth: 0 }, { line: 2, end: 3, depth: 1 }]],
  ["nested multi-line json keys", "{\n  \"outer\": {\n    \"inner\": [\n      1\n    ]\n  },\n  \"flat\": 1\n}\n", json(),
    [{ line: 2, end: 5, depth: 0 }, { line: 3, end: 4, depth: 1 }]],
  ["markdown sections closed by a sibling heading", "# One\n\n## Two\n\n### Three\ntext\n## Four\ntext\n", markdown(),
    [{ line: 1, end: 9, depth: 0 }, { line: 3, end: 6, depth: 1 }, { line: 5, end: 6, depth: 2 }, { line: 7, end: 9, depth: 1 }]],
  ["a definition on its parent's line, whose children move up", "mod a { impl B {\n    fn f() {\n        x();\n    }\n} }\n", rust(),
    [{ line: 1, end: 4, depth: 0 }, { line: 2, end: 3, depth: 1 }]],
  ["a cuda namespace, templated class and kernel, leaving out a one-line struct",
    "namespace ns {\ntemplate <typename T>\nclass Grid {\n  void fill(T v) {\n    run(v);\n  }\n};\nstruct Flat { int x; };\n__global__ void kernel(float* x,\n                       int n)\n{\n  x[0] = n;\n}\n}\n",
    await loaded("kernel.cu"),
    [{ line: 1, end: 13, depth: 0 }, { line: 3, end: 6, depth: 1 }, { line: 4, end: 5, depth: 2 }, { line: 9, end: 12, depth: 1 }]],
  ["a go struct and a method, but not its function literal",
    "package main\ntype Point struct {\n\tX int\n}\nfunc (p Point) Run() {\n\tgo func() {\n\t\twork()\n\t}()\n}\n",
    await loaded("main.go"),
    [{ line: 2, end: 3, depth: 0 }, { line: 5, end: 8, depth: 0 }]],
  ["a java enum and method in a class, but not a lambda",
    "class Shape {\n  enum Kind {\n    ROUND,\n  }\n  void draw() {\n    Runnable r = () -> {\n      paint();\n    };\n  }\n}\n",
    await loaded("Shape.java"),
    [{ line: 1, end: 9, depth: 0 }, { line: 2, end: 3, depth: 1 }, { line: 5, end: 8, depth: 1 }]],
  ["a php class method and a function",
    "<?php\nclass Shape {\n  function area() {\n    return 1;\n  }\n}\nfunction draw() {\n  return 2;\n}\n",
    await loaded("index.php"),
    [{ line: 2, end: 5, depth: 0 }, { line: 3, end: 4, depth: 1 }, { line: 7, end: 8, depth: 0 }]],
  ["an astro frontmatter function and a style rule",
    "---\nfunction greet(name: string) {\n  return name\n}\n---\n<style>\n  .a {\n    color: red;\n  }\n</style>\n",
    await loaded("src/pages/index.astro"),
    [{ line: 2, end: 3, depth: 0 }, { line: 6, end: 9, depth: 0 }, { line: 7, end: 8, depth: 1 }]],
  ["astro template elements, leaving out a self-closing tag and a one-line element",
    "<main>\n  <Card\n    title=\"a\"\n  />\n  <ul>\n    <li>\n      {item}\n    </li>\n    <li><b>x</b></li>\n  </ul>\n</main>\n",
    await loaded("src/pages/index.astro"),
    [{ line: 1, end: 10, depth: 0 }, { line: 5, end: 9, depth: 1 }, { line: 6, end: 7, depth: 2 }]],
  ["an element on its parent's line", "<ul><li>\n  a\n</li></ul>\n", await loaded("list.astro"),
    [{ line: 1, end: 2, depth: 0 }]],
  ["an html script function and a style rule",
    "<script>\nfunction run() {\n  work()\n}\n</script>\n<style>\n.a {\n  color: red;\n}\n</style>\n",
    await loaded("index.html"),
    [{ line: 1, end: 4, depth: 0 }, { line: 2, end: 3, depth: 1 }, { line: 6, end: 9, depth: 0 }, { line: 7, end: 8, depth: 1 }]],
  ["html page sections", "<body>\n  <section>\n    <p>a</p>\n  </section>\n</body>\n", await loaded("index.html"),
    [{ line: 1, end: 4, depth: 0 }, { line: 2, end: 3, depth: 1 }]],
  ["a vue typescript setup function",
    "<script setup lang=\"ts\">\nfunction run(): void {\n  work()\n}\n</script>\n",
    await loaded("App.vue"),
    [{ line: 1, end: 4, depth: 0 }, { line: 2, end: 3, depth: 1 }]],
  ["vue template elements", "<template>\n  <div>\n    <p>{{ x }}</p>\n  </div>\n</template>\n", await loaded("App.vue"),
    [{ line: 1, end: 4, depth: 0 }, { line: 2, end: 3, depth: 1 }]],
  ["typst sections closed by a sibling heading", TYPST_SECTIONS, TYPST,
    [{ line: 1, end: 9, depth: 0 }, { line: 3, end: 6, depth: 1 }, { line: 5, end: 6, depth: 2 }, { line: 7, end: 9, depth: 1 }]],
  ["a multi-line typst function, ending before its closing brace",
    "#let greet(name) = {\n  let message = \"hi \"\n  message + name\n}\ntext\n", TYPST,
    [{ line: 1, end: 3, depth: 0 }]],
  ["nested typst functions", NESTED_TYPST, TYPST, [{ line: 1, end: 5, depth: 0 }, { line: 2, end: 3, depth: 1 }]],
  ["typst parameters across lines, ending on the body's line", "#let total(\n  a,\n  b,\n) = a + b\n", TYPST,
    [{ line: 1, end: 4, depth: 0 }]],
  ["typst one-line definitions", "#let double(x) = x * 2\n#let pi = 3.14\n#show heading: set text(red)\n", TYPST, []],
  ["typst brackets in strings, comments and raw",
    "#let f(x) = {\n  let s = \"}\"\n  // }\n  /* } */\n  `}`\n  x\n}\n#let card(body) = [\n  A ( and { and `]`\n  #body\n]\n", TYPST,
    [{ line: 1, end: 6, depth: 0 }, { line: 8, end: 10, depth: 0 }]],
  ["typst definitions and show rules under headings",
    "= Setup\n#let f(x) = {\n  x\n}\n== Use\n#show heading: it => [\n  #it.body\n]\n", TYPST,
    [{ line: 1, end: 9, depth: 0 }, { line: 2, end: 3, depth: 1 }, { line: 5, end: 9, depth: 1 }, { line: 6, end: 7, depth: 2 }]],
  ["typst heading markers in raw and in a bracket, which pins as a call", "```\n= raw\n```\n#figure[\n= Inside\n]\n", TYPST,
    [{ line: 4, end: 5, depth: 0 }]],
  ["a typst definition on its parent's line", "#let a = 1; #let b = {\n  let c() = {\n    2\n  }\n}\n", TYPST,
    [{ line: 1, end: 4, depth: 0 }, { line: 2, end: 3, depth: 1 }]],
  ["multi-line typst calls and named arguments, but not one-line items or calls", TYPST_CALLS, TYPST,
    [{ line: 1, end: 6, depth: 0 }, { line: 3, end: 5, depth: 1 }]],
  ["a typst figure holding a table, and a content block",
    "#figure(\n  table(\n    columns: 2,\n    [a], [b],\n  ),\n  caption: [T],\n)\n#block[\n  text\n]\n", TYPST,
    [{ line: 1, end: 6, depth: 0 }, { line: 2, end: 4, depth: 1 }, { line: 8, end: 9, depth: 0 }]],
  ["a typst list item that opens a multi-line call", "#list(\n  [one],\n  [two #f(\n    x,\n  )],\n)\n", TYPST,
    [{ line: 1, end: 5, depth: 0 }, { line: 3, end: 4, depth: 1 }]],
  ["a typst line that closes one call and opens another", "#f(\n  a,\n)[\n  body\n]\n", TYPST,
    [{ line: 1, end: 3, depth: 0 }, { line: 3, end: 4, depth: 0 }]],
  ["typst calls under a heading", "= CV\n#cvEntry(\n  a: 1,\n)\n", TYPST,
    [{ line: 1, end: 5, depth: 0 }, { line: 2, end: 3, depth: 1 }]],
  ["typst brackets in one-line calls, strings, comments, raw and markup",
    "#f(a, \"(\")\n#g(\"[\", [x])\n// #h(\n/* #h( */\n`#h(`\n```typ\n#h(\n```\ntext ( and { in markup\n", TYPST, []],
  ["latex sections nested by level, starred too, ending before the document's end", LATEX_SECTIONS, LATEX,
    [{ line: 3, end: 14, depth: 0 }, { line: 4, end: 14, depth: 1 }, { line: 5, end: 12, depth: 2 }, { line: 7, end: 12, depth: 3 },
      { line: 9, end: 12, depth: 4 }, { line: 10, end: 12, depth: 5 }, { line: 11, end: 12, depth: 6 }, { line: 13, end: 14, depth: 2 }]],
  ["nested latex environments, leaving out one-line ones", LATEX_ENVIRONMENTS, LATEX,
    [{ line: 1, end: 6, depth: 0 }, { line: 3, end: 4, depth: 1 }, { line: 9, end: 10, depth: 0 }]],
  ["latex sections inside an environment, ending with it",
    "\\begin{document}\n\\section{A}\n\\begin{frame}\n\\subsection{B}\ntext\n\\end{frame}\ntext\n\\end{document}\n", LATEX,
    [{ line: 2, end: 7, depth: 0 }, { line: 3, end: 5, depth: 1 }, { line: 4, end: 5, depth: 2 }]],
  ["latex commands in comments, verbatim and \\verb, after an escaped percent",
    "% \\section{No}\n50\\% done \\begin{itemize}\n\\item x\n\\end{itemize}\n\\begin{verbatim}\n\\section{No} % \\end{itemize}\n\\end{verbatim}\n"
      + "\\verb|\\begin{quote}| text\n\\begin{quote} % \\end{quote}\nq\n\\end{quote}\n", LATEX,
    [{ line: 2, end: 3, depth: 0 }, { line: 5, end: 6, depth: 0 }, { line: 9, end: 10, depth: 0 }]],
  ["multi-line latex definitions, but not one-line ones or the commands in their bodies",
    "\\newcommand{\\one}{x}\n\\newcommand{\\two}[1]{%\n  \\section{#1}\n}\n\\newenvironment{box}{%\n  \\begin{center}\n}{%\n  \\end{center}\n}\n\\section{After}\ntext\n",
    LATEX, [{ line: 2, end: 3, depth: 0 }, { line: 5, end: 8, depth: 0 }, { line: 10, end: 12, depth: 0 }]],
  ["a latex environment on its parent's line", "\\begin{figure}\\begin{center}\n  x\n\\end{center}\\end{figure}\n", LATEX,
    [{ line: 1, end: 2, depth: 0 }]],
  ["a latex \\end that matches no \\begin", "\\begin{a}\n\\end{b}\nx\n\\end{a}\n", LATEX, [{ line: 1, end: 3, depth: 0 }]],
  ["plain text", "fn f() {\n    x();\n}\n", [], []],
])("scopes of %s", (_, doc, language, expected) => {
  const state = parsed(doc, language)
  expect(scopes(state, 0, state.doc.length)).toEqual(expected)
})

test.each<[string, string, Extension, [number, number], number[]]>([
  ["rust inside the innermost function", NESTED_RUST, rust(), [4, 4], [1, 2, 3]],
  ["rust below every definition", NESTED_RUST, rust(), [8, 9], []],
  ["markdown inside a nested section", "# One\n\n## Two\n\n### Three\ntext\n## Four\ntext\n", markdown(), [6, 6], [1, 3, 5]],
  ["typst inside the inner function", NESTED_TYPST, TYPST, [3, 3], [1, 2]],
  ["typst below the outer function", NESTED_TYPST, TYPST, [7, 7], []],
  ["typst inside a nested section", TYPST_SECTIONS, TYPST, [6, 6], [1, 3, 5]],
  ["typst inside a call's argument", TYPST_CALLS, TYPST, [4, 4], [1, 3]],
  ["latex inside a nested environment", LATEX_ENVIRONMENTS, LATEX, [4, 4], [1, 3]],
  ["latex inside a nested section", LATEX_SECTIONS, LATEX, [12, 12], [3, 4, 5, 7, 9, 10, 11]],
  ["latex below every section", LATEX_SECTIONS, LATEX, [15, 15], []],
])("scopes overlapping a range of %s include its enclosing scopes", (_, doc, language, [first, last], lines) => {
  const state = parsed(doc, language)
  expect(scopes(state, ...lineRange(state, first, last)).map(scope => scope.line)).toEqual(lines)
})

test("typst sections overlapping a range end at the headings below it", () => {
  const state = parsed(TYPST_SECTIONS, TYPST)
  expect(scopes(state, ...lineRange(state, 4, 4))).toEqual([{ line: 1, end: 9, depth: 0 }, { line: 3, end: 6, depth: 1 }])
})

const geometry = (top: number) => ({ top, lineHeight: LINE_HEIGHT, lineTop: (line: number) => (line - 1) * LINE_HEIGHT, lineBottom: (line: number) => line * LINE_HEIGHT })

test.each<[string, Scope[], number, number, Placement]>([
  ["nothing before anything scrolls", NESTED, 0, 5, { lines: [], shift: 0 }],
  ["one header scrolled off", [{ line: 1, end: 20, depth: 0 }, { line: 10, end: 15, depth: 1 }], 10, 5, { lines: [1], shift: 0 }],
  ["three nested headers", NESTED, 15, 5, { lines: [1, 2, 3], shift: 0 }],
  ["no more headers than the cap", NESTED, 15, 2, { lines: [1, 2], shift: 0 }],
  ["a scope ending inside its slot slides up", NESTED, 75, 5, { lines: [1, 2, 3], shift: -5 }],
  ["a scope ending exactly at its slot's bottom", NESTED, 70, 5, { lines: [1, 2, 3], shift: 0 }],
  ["a scope whose end passed its slot", NESTED, 91, 5, { lines: [1, 2], shift: 0 }],
])("the band pins %s", (_, candidates, top, max, expected) => {
  expect(stickyLayout(candidates, geometry(top), max)).toEqual(expected)
})

test.each<[string, number, number]>([
  ["a tall editor", 600, 5],
  ["a short editor, to a third of its height", 90, 3],
  ["an editor shorter than three lines", 20, 0],
])("%s pins up to its cap", (_, height, max) => {
  expect(maxStickyLines(height, LINE_HEIGHT)).toBe(max)
})

test.each<[string, number | null, boolean[]]>([
  ["no fold keeps every scope", null, [false, false, false]],
  ["a folded method hides only its own scope", 3, [false, false, true]],
  ["a folded impl hides itself and the method inside it", 2, [false, true, true]],
  ["a folded module hides every scope", 1, [true, true, true]],
])("folds and sticky scopes: %s", (_, folded, expected) => {
  let state = parsed(NESTED_RUST, [rust(), codeFolding()])
  if (folded !== null) {
    const line = state.doc.line(folded)
    state = state.update({ effects: foldEffect.of(foldable(state, line.from, line.to)!) }).state
  }
  expect(scopes(state, 0, state.doc.length).map(scope => foldedAway(state, scope))).toEqual(expected)
})
