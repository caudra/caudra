import { TreeFragment, type Parser, type SyntaxNode, type Tree } from "@lezer/common"

import { isUnstarted } from "@/chat/calls"
import { shownOf } from "@/chat/tools/output"
import { toolEntry } from "@/chat/tools/registry"
import type { ChatSession, ToolItem } from "@/chat/types"
import { parseGrid } from "@/sheet/grid"

/** Past these, a draft counts the rows and columns its grid holds instead of keeping them. */
export const DRAFT_ROWS = 200
export const DRAFT_COLUMNS = 50
export const DRAFT_CELLS = 2_000
const SHEET = "sheet"
const WRITE = "write"
const DRAWING = "drawing"
/** The members of `drawing` that write the drawing their first argument names. */
const DRAWING_WRITES: ReadonlySet<string> = new Set(["create", "add", "update", "delete"])
/** The members of `drawing` that take element skeletons: `add` as its second argument, `create` as
 * the `elements` of its options. */
const DRAWING_ADDS: ReadonlySet<string> = new Set(["create", "add"])
const CREATE = "create"
const ELEMENTS = "elements"
/** The most skeletons one call takes, as the `drawing` module bounds them. */
export const DRAFT_SKELETONS = 2_000
/** The entries of a skeleton list that add nothing to draw. */
const UNDRAWN_ENTRIES: ReadonlySet<unknown> = new Set(["delete", "cameraUpdate"])
/** The fields of an arrow that bind an end to an element by its id. */
const BOUND_ENDS = ["start", "end"] as const
const LEGACY_BINDINGS = ["startBinding", "endBinding"] as const
const LIST_PUNCTUATION: ReadonlySet<string> = new Set(["[", ",", "]"])
const OBJECT_PUNCTUATION: ReadonlySet<string> = new Set(["{", ",", "}"])
const CLOSERS: Readonly<Record<string, string>> = { ObjectExpression: "}", ArrayExpression: "]" }
const SIGNS: Readonly<Record<string, number>> = { "-": -1, "+": 1 }
const NUMBER_SEPARATOR = /_/g
/** What a value holds where it is not written out as plain literals. */
const WITHDRAWN = Symbol("withdrawn")
const NO_PATHS: readonly string[] = []
const OPENERS: ReadonlySet<string> = new Set(["open", "create"])
const BINDINGS: ReadonlySet<string> = new Set(["const", "let"])
const LITERALS: ReadonlySet<string> = new Set(["String", "TemplateString"])
const PUNCTUATION: ReadonlySet<string> = new Set(["(", ",", ")"])
const BACKSLASH = "\\"
const BACKTICK = "`"
const DOLLAR = "$"
const OPEN_BRACE = "{"
const CLOSE_BRACE = "}"
const LINE = "\n"
const RETURN = "\r"
const CONTINUATIONS: ReadonlySet<string> = new Set([LINE, "\u2028", "\u2029"])
const ESCAPES: Readonly<Record<string, string>> = { n: LINE, t: "\t", r: RETURN, b: "\b", f: "\f", v: "\v" }
const BYTE_ESCAPE = { letter: "x", digits: 2 }
const UNIT_ESCAPE = { letter: "u", digits: 4 }
const NULL_ESCAPE = { letter: "0", text: "\0" }
const HEX = /^[0-9a-fA-F]$/
const DIGIT = /^[0-9]$/
const MAX_CODE_POINT = 0x10ffff
const HIGH_SURROGATES = { from: 0xd800, to: 0xdbff }
const NO_DRAFTS: readonly CallDrafts[] = []
/** An escape the code stops in the middle of. */
const CUT = "cut"
/** How many parses stay at hand, so a snippet that grew from one of them parses only what it added. */
const KEPT_PARSES = 4

/** The workbook a write names: a path, or the variable holding a handle that no earlier line of the
 * snippet gives the path of. */
export type DraftBook = { path: string } | { variable: string }

/** A `sheet.write` call of a snippet the model may still be writing. */
export interface DraftedWrite {
  book: DraftBook
  anchor: string
  /** The grid's first rows, each cut to its first columns, within the cell cap. */
  rows: string[][]
  /** How many rows the grid holds past `rows`, and how many columns its widest row holds past the
   * widest of `rows`. */
  more: { rows: number; columns: number }
  /** The grid's literal is closed, so its rows no longer change. */
  complete: boolean
}

/** A call that has yet to start, and the writes its snippet drafts. */
export interface CallDrafts {
  key: string
  /** The model is still writing the call. */
  drafting: boolean
  writes: DraftedWrite[]
}

/** A value written out as literals alone. */
export type Plain = string | number | boolean | null | Plain[] | { [field: string]: Plain }

/** An element skeleton written out as literals alone. */
export type Skeleton = { [field: string]: Plain }

/** A `drawing.add` or `drawing.create` call of a snippet the model may still be writing. */
export interface DraftedAdd {
  /** The drawing the call names, when its first argument names one as `draftedDrawings` reads it. */
  path: string | null
  /** The skeletons the model finished writing that draw something, in order, without the skeleton
   * it is still writing. */
  skeletons: Skeleton[]
}

interface Literal {
  text: string
  complete: boolean
}

type Escape = { text: string; end: number } | typeof CUT | null

interface Binding {
  path: string
  declared: number
  scope: { from: number; to: number }
}

interface Scan {
  writes: SyntaxNode[]
  definitions: Map<string, number>
  assigned: Set<string>
  bindings: Map<string, Binding>
}

interface Parse {
  parser: Parser
  code: string
  tree: Tree
  fragments: readonly TreeFragment[]
}

const parses: Parse[] = []
const sessionsDrafted = new WeakMap<object, { openCalls: readonly string[]; parser: Parser; drafts: readonly CallDrafts[] }>()
const sessionsDrawing = new WeakMap<object, { openCalls: readonly string[]; parser: Parser; paths: readonly string[] }>()

/** The writes each of `session`'s calls that has yet to start drafts, in the order the calls
 * opened, read again whenever the session changes. The same session gives the same list. */
export function sessionDrafts(session: Pick<ChatSession, "entities" | "openCalls">, parser: Parser): readonly CallDrafts[] {
  const cached = sessionsDrafted.get(session.entities)
  if (cached?.openCalls === session.openCalls && cached.parser === parser) return cached.drafts
  const found = session.openCalls.flatMap((key) => {
    const item = session.entities[key]
    if (item?.type !== "tool") return []
    const snippet = unstartedSnippet(item)
    const writes = snippet === null ? [] : draftedWrites(snippet, parser)
    return writes.length === 0 ? [] : [{ key, drafting: item.call.execution === "drafting", writes }]
  })
  const drafts = found.length === 0 ? NO_DRAFTS : found
  sessionsDrafted.set(session.entities, { openCalls: session.openCalls, parser, drafts })
  return drafts
}

/** The paths of the drawings that `session`'s calls that have yet to start draft writes to, as their
 * snippets name them, read again whenever the session changes. */
export function sessionDrawingDrafts(session: Pick<ChatSession, "entities" | "openCalls">, parser: Parser): readonly string[] {
  const cached = sessionsDrawing.get(session.entities)
  if (cached?.openCalls === session.openCalls && cached.parser === parser) return cached.paths
  const found = session.openCalls.flatMap((key) => {
    const item = session.entities[key]
    const snippet = item?.type === "tool" ? unstartedSnippet(item) : null
    return snippet === null ? [] : draftedDrawings(snippet, parser)
  })
  const paths = found.length === 0 ? NO_PATHS : found
  sessionsDrawing.set(session.entities, { openCalls: session.openCalls, parser, paths })
  return paths
}

/** `sessionDrafts` of the session the chat shows. */
export function activeSessionDrafts(
  { sessions, activeSessionId }: { sessions: Readonly<Record<string, ChatSession>>; activeSessionId: string | null },
  parser: Parser
): readonly CallDrafts[] {
  const session = activeSessionId === null ? undefined : sessions[activeSessionId]
  return session ? sessionDrafts(session, parser) : NO_DRAFTS
}

/** The snippet a code call shows while it has yet to start. */
function unstartedSnippet({ call }: ToolItem): string | null {
  if (!isUnstarted(call.execution)) return null
  const shown = shownOf(call.structured, toolEntry(call.structured?.card?.family, call.toolName).drafts)
  return shown?.kind === "output" && shown.proposed && "Code" in shown.output ? shown.output.Code.code : null
}

/** The `sheet.write(book, anchor, grid)` calls `code` makes, as far as it goes, in order. Only a
 * call whose anchor is a string literal and whose grid is one string or template literal without
 * interpolation counts, and a grid the server would refuse once whole counts for nothing. */
export function draftedWrites(code: string, parser: Parser): DraftedWrite[] {
  if (!code.includes(SHEET)) return []
  const scan = scanned(code, parser, (call) => moduleMember(code, call, SHEET) === WRITE, bind)
  if (scan.definitions.has(SHEET)) return []
  return scan.writes.flatMap((call) => {
    const write = draftedWrite(code, call, scan)
    return write === null ? [] : [write]
  })
}

/** The paths of the drawings the `drawing` calls that `code` makes write to, as far as it goes, in
 * order. Only a call whose first argument is a whole string literal counts, or a variable that one
 * `const` or `let` before it sets to one and nothing assigns again. */
export function draftedDrawings(code: string, parser: Parser): string[] {
  if (!code.includes(DRAWING)) return []
  const scan = scanned(code, parser, (call) => DRAWING_WRITES.has(moduleMember(code, call, DRAWING) ?? ""), bindText)
  if (scan.definitions.has(DRAWING)) return []
  return scan.writes.flatMap((call) => {
    const [target] = argumentsOf(code, call) ?? []
    const path = target === undefined ? null : drawingPath(code, target, call, scan)
    return path === null ? [] : [path]
  })
}

/** The path the first argument `target` of the `drawing` call `call` names, or null. */
function drawingPath(code: string, target: SyntaxNode, call: SyntaxNode, scan: Scan): string | null {
  const named = bookOf(code, target, call, scan)
  return named !== null && "path" in named && (target.name === "VariableName" || literalOf(code, target)?.complete) ? named.path : null
}

/** The `drawing.add` and `drawing.create` calls `code` makes, as far as it goes, in order, each with
 * the skeletons the model finished writing. A call shows nothing once its list holds anything but
 * literals: a spread, a name, a call, or a template that interpolates. */
export function draftedAdds(code: string, parser: Parser): DraftedAdd[] {
  if (!code.includes(DRAWING)) return []
  const scan = scanned(code, parser, (call) => DRAWING_ADDS.has(moduleMember(code, call, DRAWING) ?? ""), bindText)
  if (scan.definitions.has(DRAWING)) return []
  return scan.writes.flatMap((call) => {
    const args = argumentsOf(code, call)
    const list = args?.[1] && (moduleMember(code, call, DRAWING) === CREATE ? fieldOf(code, args[1], ELEMENTS) : args[1])
    const skeletons = list ? draftedSkeletons(code, list) : null
    return skeletons?.length ? [{ path: drawingPath(code, args![0], call, scan), skeletons }] : []
  })
}

/** The skeletons of the list `list` the model finished writing that draw something, or null when the
 * list is not a list of literals. */
function draftedSkeletons(code: string, list: SyntaxNode): Skeleton[] | null {
  if (list.name !== "ArrayExpression") return null
  const skeletons: Skeleton[] = []
  for (let entry = list.firstChild; entry && skeletons.length < DRAFT_SKELETONS; entry = entry.nextSibling) {
    if (LIST_PUNCTUATION.has(entry.name)) continue
    if (entry.type.isError) {
      if (entry.from < code.length) return null
      continue
    }
    if (entry.to >= code.length && !(entry.name === "ObjectExpression" && closed(code, entry))) break
    const skeleton = plainOf(code, entry)
    if (skeleton === WITHDRAWN || skeleton === null || typeof skeleton !== "object" || Array.isArray(skeleton)) return null
    if (!UNDRAWN_ENTRIES.has(skeleton.type)) skeletons.push(skeleton)
  }
  return withKnownEnds(skeletons)
}

/** `skeletons` with each arrow end bound to an element the list does not hold left unbound, since
 * only the drawing the call adds to holds it. */
function withKnownEnds(skeletons: Skeleton[]): Skeleton[] {
  const ids = new Set(skeletons.map(({ id }) => id).filter((id) => typeof id === "string"))
  const known = (end: Plain | undefined, field: string) => !end || typeof end !== "object" || Array.isArray(end) || typeof end[field] !== "string" || ids.has(end[field])
  return skeletons.map((skeleton) => {
    const unknown = [...BOUND_ENDS.filter((end) => !known(skeleton[end], "id")), ...LEGACY_BINDINGS.filter((end) => !known(skeleton[end], "elementId"))]
    if (unknown.length === 0) return skeleton
    const kept = { ...skeleton }
    for (const end of unknown) delete kept[end]
    return kept
  })
}

/** The value of the field `field` of the object literal `node`, as far as the code goes. */
function fieldOf(code: string, node: SyntaxNode, field: string): SyntaxNode | null {
  if (node.name !== "ObjectExpression") return null
  for (const property of node.getChildren("Property")) {
    const key = property.firstChild
    if (key && keyOf(code, key) === field && key.nextSibling?.name === ":") return key.nextSibling.nextSibling
  }
  return null
}

/** Whether the code closes the object or list literal `node`. */
function closed(code: string, node: SyntaxNode): boolean {
  const last = node.lastChild
  return last !== null && last.name === CLOSERS[node.name] && last.to - last.from === 1 && last.to <= code.length
}

/** The name a property's key `key` gives it, or null where the code computes it. */
function keyOf(code: string, key: SyntaxNode): string | null {
  if (key.name === "PropertyDefinition") return text(code, key)
  if (key.name === "Number") {
    const value = numberOf(text(code, key))
    return value === null ? null : String(value)
  }
  const literal = literalOf(code, key)
  return literal?.complete ? literal.text : null
}

/** The value the literal `node` writes out, or `WITHDRAWN` where it holds anything else. */
function plainOf(code: string, node: SyntaxNode): Plain | typeof WITHDRAWN {
  switch (node.name) {
    case "String":
    case "TemplateString": {
      const literal = literalOf(code, node)
      return literal?.complete ? literal.text : WITHDRAWN
    }
    case "Number":
      return numberOf(text(code, node)) ?? WITHDRAWN
    case "BooleanLiteral":
      return text(code, node) === "true"
    case "null":
      return null
    case "UnaryExpression": {
      const sign = node.firstChild && SIGNS[text(code, node.firstChild)]
      const operand = node.lastChild
      const value = operand?.name === "Number" ? numberOf(text(code, operand)) : null
      return sign && value !== null ? sign * value : WITHDRAWN
    }
    case "ArrayExpression":
      return closed(code, node) ? plainList(code, node) : WITHDRAWN
    case "ObjectExpression":
      return closed(code, node) ? plainObject(code, node) : WITHDRAWN
    default:
      return WITHDRAWN
  }
}

function plainList(code: string, node: SyntaxNode): Plain[] | typeof WITHDRAWN {
  const values: Plain[] = []
  for (let item = node.firstChild; item; item = item.nextSibling) {
    if (LIST_PUNCTUATION.has(item.name)) continue
    const value = plainOf(code, item)
    if (value === WITHDRAWN) return WITHDRAWN
    values.push(value)
  }
  return values
}

function plainObject(code: string, node: SyntaxNode): Skeleton | typeof WITHDRAWN {
  const fields: Skeleton = Object.create(null)
  for (let property = node.firstChild; property; property = property.nextSibling) {
    if (OBJECT_PUNCTUATION.has(property.name)) continue
    const key = property.name === "Property" ? property.firstChild : null
    const name = key && keyOf(code, key)
    const value = name !== null && key!.nextSibling?.name === ":" && key!.nextSibling.nextSibling ? plainOf(code, key!.nextSibling.nextSibling) : WITHDRAWN
    if (value === WITHDRAWN || name === null) return WITHDRAWN
    fields[name] = value
  }
  return { ...fields }
}

/** The number the numeric literal `literal` writes, or null for a BigInt or one past a float's range. */
function numberOf(literal: string): number | null {
  const value = Number(literal.replace(NUMBER_SEPARATOR, ""))
  return Number.isFinite(value) ? value : null
}

/** The syntax of `code`, reusing what a recent parse of its start found, as each piece the model
 * writes only adds to the end. */
function syntax(code: string, parser: Parser): Tree {
  const index = parses.findIndex((parse) => parse.parser === parser && code.startsWith(parse.code))
  const [earlier] = index === -1 ? [] : parses.splice(index, 1)
  if (earlier?.code === code) {
    parses.unshift(earlier)
    return earlier.tree
  }
  const end = earlier?.code.length ?? 0
  const kept = earlier ? TreeFragment.applyChanges(earlier.fragments, [{ fromA: end, toA: end, fromB: end, toB: code.length }]) : []
  const tree = parser.parse(code, kept)
  parses.unshift({ parser, code, tree, fragments: TreeFragment.addTree(tree, kept) })
  parses.length = Math.min(parses.length, KEPT_PARSES)
  return tree
}

/** The calls of `code` that `writes` picks, with what `bind` keeps of its declarations. */
function scanned(code: string, parser: Parser, writes: (call: SyntaxNode) => boolean, bind: (code: string, declaration: SyntaxNode, bindings: Map<string, Binding>) => void): Scan {
  const scan: Scan = { writes: [], definitions: new Map(), assigned: new Set(), bindings: new Map() }
  syntax(code, parser).iterate({
    enter: (ref) => {
      switch (ref.name) {
        case "CallExpression":
          if (writes(ref.node)) scan.writes.push(ref.node)
          break
        case "VariableDefinition": {
          const name = code.slice(ref.from, ref.to)
          scan.definitions.set(name, (scan.definitions.get(name) ?? 0) + 1)
          break
        }
        case "AssignmentExpression": {
          const target = ref.node.firstChild
          if (target?.name === "VariableName") scan.assigned.add(text(code, target))
          break
        }
        case "VariableDeclaration":
          bind(code, ref.node, scan.bindings)
      }
    },
  })
  return scan
}

/** The member of the module `module` that `call` calls, if it calls one. */
function moduleMember(code: string, call: SyntaxNode, module: string): string | null {
  const callee = call.firstChild
  const object = callee?.name === "MemberExpression" ? callee.firstChild : null
  const property = callee?.lastChild
  return object && property && text(code, object) === module ? text(code, property) : null
}

/** Keeps each `const|let name = await sheet.open|create("path", …)` of `declaration`. */
function bind(code: string, declaration: SyntaxNode, bindings: Map<string, Binding>) {
  bindValues(code, declaration, bindings, (value) => {
    const opened = value.name === "AwaitExpression" ? value.lastChild : null
    if (!opened || !OPENERS.has(moduleMember(code, opened, SHEET) ?? "")) return null
    const [path] = argumentsOf(code, opened) ?? []
    return path === undefined ? null : literalOf(code, path)
  })
}

/** Keeps each `const|let name = "path"` of `declaration` whose literal is whole. */
function bindText(code: string, declaration: SyntaxNode, bindings: Map<string, Binding>) {
  bindValues(code, declaration, bindings, (value) => {
    const literal = literalOf(code, value)
    return literal?.complete ? literal : null
  })
}

/** Keeps each name `declaration` declares with `const` or `let` whose value `path` reads a path from. */
function bindValues(code: string, declaration: SyntaxNode, bindings: Map<string, Binding>, path: (value: SyntaxNode) => Literal | null) {
  const keyword = declaration.firstChild
  const scope = declaration.parent
  if (!keyword || !BINDINGS.has(keyword.name) || !scope) return
  for (let name = keyword.nextSibling; name; name = name.nextSibling) {
    if (name.name !== "VariableDefinition") continue
    let equals = name.nextSibling
    if (equals?.name === "TypeAnnotation") equals = equals.nextSibling
    const value = equals?.name === "Equals" ? equals.nextSibling : null
    const literal = value ? path(value) : null
    if (literal) bindings.set(text(code, name), { path: literal.text, declared: declaration.to, scope: { from: scope.from, to: scope.to } })
  }
}

function draftedWrite(code: string, call: SyntaxNode, scan: Scan): DraftedWrite | null {
  const args = argumentsOf(code, call)
  if (args?.length !== 3) return null
  const book = bookOf(code, args[0], call, scan)
  const anchor = literalOf(code, args[1])
  const grid = literalOf(code, args[2])
  if (book === null || anchor === null || grid === null) return null
  const { rows, unclosed } = parseGrid(grid.text)
  if (grid.complete && unclosed) return null
  return { book, anchor: anchor.text, ...bounded(rows), complete: grid.complete }
}

/** The arguments of `call`, a spread counting as one of its own, or null where its list holds a
 * syntax error before where the code stops. */
function argumentsOf(code: string, call: SyntaxNode): SyntaxNode[] | null {
  const list = call.getChild("ArgList")
  if (!list) return null
  const args: SyntaxNode[] = []
  for (let child = list.firstChild; child; child = child.nextSibling) {
    if (child.type.isError && child.from < code.length) return null
    if (!child.type.isError && !child.type.isSkipped && !PUNCTUATION.has(child.name)) args.push(child)
  }
  return args
}

function bookOf(code: string, node: SyntaxNode, call: SyntaxNode, { definitions, assigned, bindings }: Scan): DraftBook | null {
  if (node.name !== "VariableName") {
    const path = literalOf(code, node)
    return path && { path: path.text }
  }
  const variable = text(code, node)
  const binding = bindings.get(variable)
  const known =
    binding !== undefined &&
    definitions.get(variable) === 1 &&
    !assigned.has(variable) &&
    binding.declared <= call.from &&
    binding.scope.from <= call.from &&
    call.to <= binding.scope.to
  return known ? { path: binding.path } : { variable }
}

function bounded(grid: string[][]): Pick<DraftedWrite, "rows" | "more"> {
  const rows: string[][] = []
  let cells = 0
  let widest = 0
  let widestKept = 0
  let full = false
  for (const row of grid) {
    widest = Math.max(widest, row.length)
    const kept = row.length > DRAFT_COLUMNS ? row.slice(0, DRAFT_COLUMNS) : row
    full ||= rows.length === DRAFT_ROWS || cells + kept.length > DRAFT_CELLS
    if (full) continue
    rows.push(kept)
    cells += kept.length
    widestKept = Math.max(widestKept, kept.length)
  }
  return { rows, more: { rows: grid.length - rows.length, columns: widest - widestKept } }
}

/** The value of the string or template literal `node` as far as the code goes, holding back what
 * the next piece of code could change: an escape cut short, half of a surrogate pair, a `$` that
 * may open an interpolation, and a carriage return a line feed may follow. Null for a literal that
 * interpolates, holds what JavaScript refuses, or is no literal at all. */
function literalOf(code: string, node: SyntaxNode): Literal | null {
  if (!LITERALS.has(node.name)) return null
  const quote = code[node.from]
  const template = quote === BACKTICK
  const parts: string[] = []
  let run = node.from + 1
  let at = run
  const flush = () => {
    if (at > run) parts.push(code.slice(run, at))
  }
  while (at < node.to) {
    const char = code[at]
    if (char === quote) {
      flush()
      return { text: parts.join(""), complete: true }
    }
    if (char === BACKSLASH) {
      flush()
      const escape = escaped(code, at + 1, node.to)
      if (escape === null) return null
      if (escape === CUT) return held(parts)
      parts.push(escape.text)
      at = run = escape.end
      continue
    }
    if (!template && (char === LINE || char === RETURN)) return null
    if (template && char === DOLLAR && code[at + 1] === OPEN_BRACE) return null
    if (template && char === DOLLAR && at + 1 === code.length) break
    if (template && char === RETURN) {
      flush()
      parts.push(LINE)
      at = run = code[at + 1] === LINE ? at + 2 : at + 1
      continue
    }
    at++
  }
  flush()
  return held(parts)
}

function held(parts: string[]): Literal {
  let value = parts.join("")
  if (value.endsWith(RETURN)) value = value.slice(0, -1)
  const last = value.charCodeAt(value.length - 1)
  if (last >= HIGH_SURROGATES.from && last <= HIGH_SURROGATES.to) value = value.slice(0, -1)
  return { text: value, complete: false }
}

/** The escape whose backslash comes right before `at`. */
function escaped(code: string, at: number, end: number): Escape {
  if (at >= end) return CUT
  const char = code[at]
  const simple = ESCAPES[char]
  if (simple !== undefined) return { text: simple, end: at + 1 }
  if (char === BYTE_ESCAPE.letter) return hex(code, at + 1, end, BYTE_ESCAPE.digits)
  if (char === UNIT_ESCAPE.letter) {
    if (at + 1 >= end) return CUT
    return code[at + 1] === OPEN_BRACE ? codePoint(code, at + 2, end) : hex(code, at + 1, end, UNIT_ESCAPE.digits)
  }
  if (char === NULL_ESCAPE.letter) {
    if (at + 1 >= end) return CUT
    return DIGIT.test(code[at + 1]) ? null : { text: NULL_ESCAPE.text, end: at + 1 }
  }
  if (DIGIT.test(char)) return null
  if (char === RETURN) return { text: "", end: code[at + 1] === LINE ? at + 2 : at + 1 }
  if (CONTINUATIONS.has(char)) return { text: "", end: at + 1 }
  return { text: char, end: at + 1 }
}

function hex(code: string, start: number, end: number, digits: number): Escape {
  for (let at = start; at < start + digits; at++) {
    if (at >= end) return CUT
    if (!HEX.test(code[at])) return null
  }
  return { text: String.fromCharCode(parseInt(code.slice(start, start + digits), 16)), end: start + digits }
}

function codePoint(code: string, start: number, end: number): Escape {
  let at = start
  while (at < end && HEX.test(code[at])) at++
  if (at >= end) return CUT
  const value = parseInt(code.slice(start, at), 16)
  if (at === start || code[at] !== CLOSE_BRACE || value > MAX_CODE_POINT) return null
  return { text: String.fromCodePoint(value), end: at + 1 }
}

function text(code: string, node: SyntaxNode): string {
  return code.slice(node.from, node.to)
}
