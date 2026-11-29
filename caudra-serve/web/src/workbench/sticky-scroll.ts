import type { EditorState, Extension } from "@codemirror/state"
import { EditorView, ViewPlugin, type PluginValue, type ViewUpdate } from "@codemirror/view"
import { foldedRanges, highlightingFor, language, syntaxTree } from "@codemirror/language"
import type { SyntaxNode } from "@lezer/common"
import { highlightTree } from "@lezer/highlight"

const MAX_STICKY_LINES = 5
/** The band never covers more than this share of the editor's height. */
const MAX_BAND_SHARE = 1 / 3
/** A last line holding only closing brackets or closing tags ends the scope on the line before it, as in VS Code. */
const CLOSING_LINE = /^(?:\s|[)\]}>;,]|<\/[^\s>]*>)*$/
const HEADING = /^(?:ATX|Setext)Heading(\d)$/
const INDENT = /^\s*/
const TYPST_HEADING = /^\s*(=+)/
const TYPST_BRACKETS = new Set(["paren", "squareBracket", "brace"])
const OPENING_BRACKETS = "([{"
/** A LaTeX environment boundary, a command, an escaped character, a comment, or a brace. */
const LATEX_TOKEN = /\\(?:(begin|end)\s*\{([^{}]*)\}|([a-zA-Z@]+)|.?)|%|[{}]/g
/** A last line holding only closing brackets, `\end{…}`s, and a comment ends the scope on the line before it. */
const LATEX_CLOSING_LINE = /^(?:\s|[)\]}>;,]|\\end\s*\{[^{}]*\})*(?:%.*)?$/
/** The level of each sectioning command, outermost first. */
const LATEX_LEVELS = new Map(["part", "chapter", "section", "subsection", "subsubsection", "paragraph", "subparagraph"]
  .map((name, level) => [name, level] as const))
const LATEX_DEFINITIONS = new Set(["newcommand", "renewcommand", "providecommand", "def", "gdef", "edef", "xdef",
  "newenvironment", "renewenvironment", "NewDocumentCommand", "RenewDocumentCommand", "ProvideDocumentCommand",
  "DeclareDocumentCommand", "NewDocumentEnvironment", "RenewDocumentEnvironment"])
/** Environments whose body LaTeX reads as text up to their exact `\end{…}`. */
const LATEX_VERBATIM = /^(?:verbatim|Verbatim|BVerbatim|LVerbatim|lstlisting|minted|comment|filecontents)\*?$/
/** Spans the whole body, so pinning it would only take a slot. */
const LATEX_DOCUMENT = "document"
/** A header must scroll this far above its slot to pin, so a line placed exactly at its slot
 * does not pin on a fractional scroll position. */
const SUBPIXEL = 1

/** A definition or section: its 1-based header line, the last line it keeps its header pinned
 * through, and how many definitions enclose it. */
export type Scope = { line: number; end: number; depth: number }
/** The header lines pinned at the top, outermost first, and how far the last one has slid up. */
export type Placement = { lines: number[]; shift: number }
/** Heights in document coordinates. `top` is the document height at the top of the editor. */
export type Geometry = { top: number; lineHeight: number; lineTop: (line: number) => number; lineBottom: (line: number) => number }

type Rule = (node: SyntaxNode) => boolean

const FUNCTION_VALUES = new Set(["ArrowFunction", "FunctionExpression", "ClassExpression", "ParamList"])
const always: Rule = () => true
const holdsFunction: Rule = node => {
  for (let child = node.firstChild; child; child = child.nextSibling) if (FUNCTION_VALUES.has(child.name)) return true
  return false
}
/** An element with an open tag, unlike a self-closing tag that only spans lines of attributes. */
const holdsContent: Rule = node => node.firstChild?.name === "OpenTag"
const rules = (rule: Rule, ...names: string[]) => names.map(name => [name, rule] as const)

const SCRIPT = new Map([
  ...rules(always, "FunctionDeclaration", "ClassDeclaration", "MethodDeclaration", "InterfaceDeclaration", "EnumDeclaration", "NamespaceDeclaration", "TypeAliasDeclaration"),
  ...rules(holdsFunction, "VariableDeclaration", "PropertyDeclaration", "Property"),
])
const STYLE = new Map(rules(always, "RuleSet", "MediaStatement", "SupportsStatement", "KeyframesStatement"))
/** Markup pins its elements, the definitions in its scripts, and the rules in its styles. */
const MARKUP = new Map([...SCRIPT, ...STYLE, ...rules(holdsContent, "Element")])
/** The syntax nodes that pin their first line, by the name of the editor's language. */
const DEFINITIONS: ReadonlyMap<string, ReadonlyMap<string, Rule>> = new Map([
  ["javascript", SCRIPT],
  ["typescript", SCRIPT],
  ["rust", new Map(rules(always, "FunctionItem", "ImplItem", "TraitItem", "StructItem", "EnumItem", "UnionItem", "ModItem"))],
  ["python", new Map(rules(always, "FunctionDefinition", "ClassDefinition"))],
  ["css", STYLE],
  ["html", MARKUP],
  ["vue", MARKUP],
  ["astro", MARKUP],
  ["json", new Map(rules(always, "Property"))],
  ["cpp", new Map(rules(always, "FunctionDefinition", "NamespaceDefinition", "ClassSpecifier", "StructSpecifier", "UnionSpecifier", "EnumSpecifier"))],
  ["go", new Map(rules(always, "FunctionDecl", "MethodDecl", "TypeSpec"))],
  ["java", new Map(rules(always, "ClassDeclaration", "InterfaceDeclaration", "EnumDeclaration", "RecordDeclaration", "AnnotationTypeDeclaration",
    "MethodDeclaration", "ConstructorDeclaration", "CompactConstructorDeclaration"))],
  ["php", new Map(rules(always, "ClassDeclaration", "InterfaceDeclaration", "TraitDeclaration", "EnumDeclaration", "NamespaceDefinition",
    "FunctionDefinition", "MethodDeclaration"))],
])

/** The scopes that overlap positions `from` to `to`, in document order. A scope must span more
 * than one line, and one that starts on its parent's line is left out. */
export function scopes(state: EditorState, from: number, to: number): Scope[] {
  const name = state.facet(language)?.name
  if (name === "markdown") return sections(state, from, to)
  if (name === "typst") return typstScopes(state, from, to)
  if (name === "stex") return latexScopes(state, from, to)
  const definitions = name === undefined ? undefined : DEFINITIONS.get(name)
  if (!definitions) return []
  const { doc } = state
  const found: Scope[] = []
  const open: { to: number; line: number }[] = []
  syntaxTree(state).iterate({ from, to, enter: node => {
    if (!definitions.get(node.name)?.(node.node)) return
    while (open.length && open[open.length - 1].to <= node.from) open.pop()
    const line = doc.lineAt(node.from).number
    const last = doc.lineAt(Math.max(node.from, node.to - 1)).number
    if (last <= line || open.at(-1)?.line === line) return
    found.push({ line, end: CLOSING_LINE.test(doc.line(last).text) ? last - 1 : last, depth: open.length })
    open.push({ to: node.to, line })
  } })
  return found
}

/** Markdown sections: each heading runs to the line before the next heading of its level or
 * higher, and nests under the headings of lower levels before it. */
function sections(state: EditorState, from: number, to: number): Scope[] {
  const { doc } = state
  const all: Scope[] = []
  const open: { level: number; scope: Scope }[] = []
  for (let node = syntaxTree(state).topNode.firstChild; node; node = node.nextSibling) {
    const level = HEADING.exec(node.name)?.[1]
    if (!level) continue
    const line = doc.lineAt(node.from).number
    while (open.length && open[open.length - 1].level >= Number(level)) open.pop()!.scope.end = line - 1
    const scope = { line, end: doc.lines, depth: open.length }
    all.push(scope)
    open.push({ level: Number(level), scope })
  }
  return overlapping(state, all, from, to)
}

/** Typst headings outside brackets nest like Markdown sections. A line that leaves a bracket open,
 * such as `#cvEntry(`, `description: list(`, `#block[`, or `#let f(x) = {`, runs to the line where
 * the brackets open before it close again. Brackets count only where the highlighter tokens them
 * as brackets, so those in strings, raw, comments, and markup text do not. */
function typstScopes(state: EditorState, from: number, to: number): Scope[] {
  const { doc } = state
  const all: Scope[] = []
  const headings: { level: number; scope: Scope }[] = []
  /** Each open group keeps how many brackets were open outside it. */
  const groups: { brackets: number; scope: Scope }[] = []
  const last = doc.lineAt(to).number
  const lines = doc.iterLines()
  let text = lines.next().value
  let number = 1
  let lineFrom = 0
  let brackets = 0
  /** The fewest brackets open anywhere on the current line. */
  let low = 0
  const endLine = () => {
    while (groups.length && groups[groups.length - 1].brackets >= low)
      groups.pop()!.scope.end = CLOSING_LINE.test(text) ? number - 1 : number
    if (brackets <= low || number > last || all.at(-1)?.line === number) return
    const scope = { line: number, end: doc.lines, depth: headings.length + groups.length }
    all.push(scope)
    groups.push({ brackets: low, scope })
  }
  const cursor = syntaxTree(state).cursor()
  while (cursor.next()) {
    const { name, from: start, to: end } = cursor
    if (start > lineFrom + text.length) {
      endLine()
      if (number > last && !headings.length && !groups.length) break
      while (start > lineFrom + text.length) {
        lineFrom += text.length + 1
        text = lines.next().value
        number++
      }
      low = brackets
    }
    const level = name === "heading" && start === lineFrom && !brackets ? TYPST_HEADING.exec(text)?.[1].length : undefined
    if (level) {
      while (headings.length && headings[headings.length - 1].level >= level) headings.pop()!.scope.end = number - 1
      if (number > last) continue
      const scope = { line: number, end: doc.lines, depth: headings.length }
      all.push(scope)
      headings.push({ level, scope })
    } else if (TYPST_BRACKETS.has(name))
      for (let at = start - lineFrom; at < end - lineFrom; at++)
        if (OPENING_BRACKETS.includes(text[at])) brackets++
        else low = Math.min(low, brackets = Math.max(brackets - 1, 0))
  }
  endLine()
  return overlapping(state, all, from, to)
}

/** An open LaTeX environment, section, or definition, and the scope of the nearest open entry
 * around it that pins. */
type LatexEntry = { scope: Scope | null; outer: Scope | null; environment?: string; level?: number }

/** LaTeX sections nest like Markdown sections by level, from `\part` to `\subparagraph`, and end
 * with the environment around them. An environment pins from its `\begin` to its `\end`, except
 * `document`. A `\newcommand`, `\def`, or similar whose braces stay open past its line runs to the
 * line where they close, and nothing in its body pins. Text after a `%`, the argument of `\verb`,
 * and the body of a verbatim environment do not count. */
function latexScopes(state: EditorState, from: number, to: number): Scope[] {
  const { doc } = state
  const all: Scope[] = []
  const stack: LatexEntry[] = []
  const last = doc.lineAt(to).number
  /** How many open entries pin. */
  let pinned = 0
  let number = 0
  let text = ""
  let definition: LatexEntry | null = null
  /** How many braces are open since the open definition's command. */
  let braces = 0
  /** The `\end{…}` that closes the open verbatim environment. */
  let verbatim: string | null = null
  const push = (entry: { environment?: string; level?: number }): LatexEntry => {
    const top = stack.at(-1)
    const outer = top ? top.scope ?? top.outer : null
    const scope = number <= last && outer?.line !== number && entry.environment !== LATEX_DOCUMENT
      ? { line: number, end: doc.lines, depth: outer ? outer.depth + 1 : 0 } : null
    if (scope) {
      all.push(scope)
      pinned++
    }
    const opened = { ...entry, scope, outer }
    stack.push(opened)
    return opened
  }
  /** Ends the entry at `index` on line `end`, and the entries inside it on the line before this one. */
  const close = (index: number, end: number) => {
    while (stack.length > index) {
      const entry = stack.pop()!
      if (entry === definition) definition = null
      if (!entry.scope) continue
      entry.scope.end = stack.length === index ? end : number - 1
      pinned--
    }
  }
  const closingEnd = () => LATEX_CLOSING_LINE.test(text) ? number - 1 : number
  for (const line of doc.iterLines()) {
    number++
    if (number > last && !pinned) break
    text = line
    /** Whether this line continues a definition's body. */
    const body = definition !== null && braces > 0
    LATEX_TOKEN.lastIndex = 0
    if (verbatim !== null) {
      const end = text.indexOf(verbatim)
      if (end < 0) continue
      LATEX_TOKEN.lastIndex = end + verbatim.length
      verbatim = null
      close(stack.length - 1, closingEnd())
    }
    if (!body && !text.includes("\\", LATEX_TOKEN.lastIndex)) continue
    for (let match; (match = LATEX_TOKEN.exec(text));) {
      const [token, boundary, name = "", command] = match
      if (token === "%") break
      if (token === "{") braces++
      else if (token === "}") braces = Math.max(braces - 1, 0)
      else if (command === "verb") {
        let at = LATEX_TOKEN.lastIndex
        if (text[at] === "*") at++
        const end = at < text.length ? text.indexOf(text[at], at + 1) : -1
        if (end < 0) break
        LATEX_TOKEN.lastIndex = end + 1
      } else if (body) continue
      else if (boundary === "begin") {
        push({ environment: name })
        if (!LATEX_VERBATIM.test(name)) continue
        const marker = `\\end{${name}}`
        const end = text.indexOf(marker, LATEX_TOKEN.lastIndex)
        if (end < 0) {
          verbatim = marker
          break
        }
        close(stack.length - 1, number)
        LATEX_TOKEN.lastIndex = end + marker.length
      } else if (boundary === "end") {
        let index = stack.length - 1
        while (index >= 0 && stack[index].environment !== name) index--
        if (index >= 0) close(index, closingEnd())
      } else if (command !== undefined) {
        const level = LATEX_LEVELS.get(command)
        if (level !== undefined) {
          let index = stack.length
          while (index > 0 && (stack[index - 1].level ?? -1) >= level) index--
          close(index, number - 1)
          push({ level })
        } else if (LATEX_DEFINITIONS.has(command) && !(definition && braces > 0)) {
          if (definition) close(stack.indexOf(definition), number)
          definition = push({})
          braces = 0
        }
      }
    }
    if (definition && !braces) close(stack.indexOf(definition), closingEnd())
  }
  return overlapping(state, all, from, to)
}

/** The scopes among `all` that span more than one line and overlap positions `from` to `to`. */
function overlapping(state: EditorState, all: Scope[], from: number, to: number): Scope[] {
  const first = state.doc.lineAt(from).number
  const last = state.doc.lineAt(to).number
  return all.filter(scope => scope.end > scope.line && scope.line <= last && scope.end >= first)
}

/** Whether a fold hides `scope`'s header, or folds its body into its header's line. */
export function foldedAway(state: EditorState, { line, end }: Scope): boolean {
  const { doc } = state
  const header = doc.line(line)
  const last = doc.line(end).from
  let hidden = false
  foldedRanges(state).between(header.from, last, (from, to) => {
    hidden = (from < header.from && header.from <= to) || (from <= header.to && last <= to)
    if (hidden) return false
  })
  return hidden
}

/** Which candidates stick, following VS Code: the scope at depth `d` takes the slot `d` lines
 * below the top once its header has scrolled above that slot, until its end passes it. A scope
 * ending inside its slot slides the last line up. */
export function stickyLayout(candidates: readonly Scope[], geometry: Geometry, max: number): Placement {
  const { top, lineHeight, lineTop, lineBottom } = geometry
  const lines: number[] = []
  let shift = 0
  for (const scope of candidates) {
    if (lines.length >= max) break
    const slot = top + scope.depth * lineHeight
    const endBottom = lineBottom(scope.end)
    if (slot - lineTop(scope.line) < SUBPIXEL || slot > endBottom) continue
    lines.push(scope.line)
    if (slot + lineHeight > endBottom) shift = endBottom - slot - lineHeight
  }
  return { lines, shift }
}

/** How many headers may pin in an editor `height` pixels tall. */
export function maxStickyLines(height: number, lineHeight: number): number {
  return Math.min(MAX_STICKY_LINES, Math.floor(height * MAX_BAND_SHARE / lineHeight))
}

/** The space between a pinned header's number and the right edge of the line numbers, as CodeMirror pads them. */
const NUMBER_PADDING = 3

/** `numbersEnd` is how far the line numbers reach into the gutters, which the change and fold gutters follow. */
type Measured = { placement: Placement; lineHeight: number; gutter: number; numbersEnd: number; indent: number; width: number }

class StickyScroll implements PluginValue {
  readonly view: EditorView
  readonly dom = document.createElement("div")
  readonly band = document.createElement("div")
  readonly measure = { key: this, read: () => this.read(), write: (measured: Measured | null) => this.write(measured) }
  shown: number[] = []
  height = 0
  lineHeight = 0
  dirty = true
  jump: { anchor: number; slot: number } | null = null

  constructor(view: EditorView) {
    this.view = view
    this.dom.className = "cm-sticky-scroll"
    this.dom.setAttribute("aria-hidden", "true")
    this.band.className = "cm-sticky-band"
    this.band.hidden = true
    this.dom.append(this.band)
    this.band.addEventListener("mousedown", this.press)
    view.scrollDOM.addEventListener("scroll", this.schedule, { passive: true })
    view.scrollDOM.prepend(this.dom)
    this.schedule()
  }

  update(update: ViewUpdate) {
    if (update.docChanged || update.transactions.some(transaction => transaction.reconfigured)
      || syntaxTree(update.state) !== syntaxTree(update.startState)) this.dirty = true
    this.schedule()
  }

  destroy() {
    this.view.scrollDOM.removeEventListener("scroll", this.schedule)
    this.dom.remove()
  }

  schedule = () => this.view.requestMeasure(this.measure)

  /** The document height at the top of the editor. */
  visibleTop(): number {
    return this.view.scrollDOM.getBoundingClientRect().top - this.view.documentTop
  }

  read(): Measured | null {
    const { view } = this
    const scroller = view.scrollDOM
    const lineHeight = view.defaultLineHeight
    if (!scroller.clientHeight || !lineHeight) return null
    const top = this.visibleTop()
    const max = maxStickyLines(scroller.clientHeight, lineHeight)
    const { doc } = view.state
    const block = (line: number) => view.lineBlockAt(doc.line(line).from)
    const candidates = scopes(view.state, view.lineBlockAtHeight(top).from, view.lineBlockAtHeight(top + max * lineHeight).to).filter(scope => !foldedAway(view.state, scope))
    const placement = stickyLayout(candidates, { top, lineHeight, lineTop: line => block(line).top, lineBottom: line => block(line).bottom }, max)
    const line = view.contentDOM.querySelector(".cm-line")
    const gutters = scroller.querySelector<HTMLElement>(":scope > .cm-gutters")
    const numbers = gutters?.querySelector(".cm-lineNumbers")
    const gutter = gutters?.offsetWidth ?? 0
    return {
      placement, lineHeight, gutter,
      numbersEnd: gutters && numbers ? numbers.getBoundingClientRect().right - gutters.getBoundingClientRect().left : gutter,
      indent: view.contentDOM.getBoundingClientRect().left - scroller.getBoundingClientRect().left + (line ? parseFloat(getComputedStyle(line).paddingLeft) : 0),
      width: scroller.clientWidth,
    }
  }

  write(measured: Measured | null) {
    if (!measured) return
    const { placement: { lines, shift }, lineHeight, gutter, numbersEnd, indent, width } = measured
    this.lineHeight = lineHeight
    this.height = lines.length ? lines.length * lineHeight + shift : 0
    this.band.hidden = !lines.length
    this.band.style.width = `${width}px`
    this.band.style.height = `${this.height}px`
    if (this.dirty || lines.join(" ") !== this.shown.join(" ")) {
      this.dirty = false
      this.shown = lines
      this.band.replaceChildren(...lines.map(line => this.row(line)))
    }
    const rows = [...this.band.children] as HTMLElement[]
    rows.forEach((row, index) => {
      const [number, text] = row.children as HTMLCollectionOf<HTMLElement>
      row.style.height = `${lineHeight}px`
      row.style.zIndex = String(rows.length - index)
      row.style.transform = index === rows.length - 1 && shift ? `translateY(${shift}px)` : ""
      number.style.width = `${gutter}px`
      number.style.paddingRight = `${gutter - numbersEnd + NUMBER_PADDING}px`
      text.style.paddingLeft = `${Math.max(indent - gutter, 0)}px`
    })
  }

  /** A pinned header: its line number, then its text in the editor's syntax colors. */
  row(number: number): HTMLElement {
    const { state } = this.view
    const line = state.doc.line(number)
    const row = document.createElement("div")
    row.className = "cm-sticky-line"
    row.dataset.line = String(number)
    const gutter = document.createElement("div")
    gutter.className = "cm-sticky-gutter"
    gutter.textContent = String(number)
    const text = document.createElement("div")
    text.className = "cm-sticky-text"
    text.style.tabSize = String(state.tabSize)
    let at = line.from
    const put = (to: number, classes: string) => {
      if (to <= at) return
      const piece = state.doc.sliceString(at, to)
      if (classes) {
        const span = document.createElement("span")
        span.className = classes
        span.textContent = piece
        text.append(span)
      } else text.append(piece)
      at = to
    }
    highlightTree(syntaxTree(state), { style: tags => highlightingFor(state, tags) }, (from, to, classes) => {
      put(from, "")
      put(Math.min(to, line.to), classes)
    }, line.from, line.to)
    put(line.to, "")
    row.append(gutter, text)
    return row
  }

  /** Shows the header's line just below the headers that still pin above it, and puts the
   * cursor at its first character. */
  press = (event: MouseEvent) => {
    const row = event.target instanceof Element ? event.target.closest<HTMLElement>(".cm-sticky-line") : null
    if (event.button !== 0 || !row) return
    event.preventDefault()
    const { view } = this
    const number = Number(row.dataset.line)
    const line = view.state.doc.line(number)
    const anchor = line.from + INDENT.exec(line.text)![0].length
    this.jump = { anchor, slot: this.shown.indexOf(number) }
    view.dispatch({ selection: { anchor }, effects: EditorView.scrollIntoView(anchor, { y: "start" }) })
    view.focus()
  }

  /** Scrolls a pressed header's line to its slot once the editor has laid it out, which a
   * scroll by the cursor's coordinates would miss by the space above the text in its line. */
  reveal(head: number): boolean {
    const jump = this.jump
    this.jump = null
    if (jump?.anchor !== head) return false
    const { scrollDOM } = this.view
    scrollDOM.scrollTop += this.view.lineBlockAt(head).top - this.visibleTop() - jump.slot * this.lineHeight
    return true
  }
}

const plugin = ViewPlugin.fromClass(StickyScroll)

const theme = EditorView.theme({
  ".cm-sticky-scroll": { position: "sticky", top: 0, left: 0, width: 0, height: 0, flex: "none", alignSelf: "flex-start", zIndex: 300 },
  ".cm-sticky-band": {
    position: "absolute", top: 0, left: 0, overflow: "hidden", cursor: "pointer",
    boxShadow: "0 1px 0 var(--border), 0 4px 6px -4px color-mix(in srgb, var(--foreground) 30%, transparent)",
  },
  ".cm-sticky-line": { position: "relative", display: "flex", backgroundColor: "var(--background)" },
  ".cm-sticky-gutter": {
    flex: "none", boxSizing: "border-box", paddingLeft: "5px", textAlign: "right",
    color: "var(--muted-foreground)", backgroundColor: "var(--muted)",
  },
  ".cm-sticky-text": { flex: "1", minWidth: 0, whiteSpace: "pre", overflow: "hidden", textOverflow: "ellipsis" },
  "@media (hover: hover)": { ".cm-sticky-line:hover .cm-sticky-text": { backgroundColor: "var(--accent)" } },
})

/** Pins the headers of the definitions and Markdown sections around the top of the editor, as
 * VS Code's sticky scroll does. Clicking a header shows its line. */
export const stickyScroll: Extension = [
  plugin, theme,
  EditorView.scrollMargins.of(view => ({ top: view.plugin(plugin)?.height ?? 0 })),
  EditorView.scrollHandler.of((view, range) => view.plugin(plugin)?.reveal(range.head) ?? false),
]
