/** A bound, from a formula's text alone, on the depth IronCalc's evaluation of it reaches in the
 * browser, in units of one `+` node, as `caudra-agent/src/code/sheet/depth.rs` measures it on
 * IronCalc's own parse. It may overestimate and never underestimates, which the shared vectors in
 * `caudra-agent/testdata/formula-depth.json` and `formula-depth-generated.json` check. Past
 * [`BROWSER_FORMULA_DEPTH`], or when the formula can recurse, the browser's engine may run out of
 * stack, which ends it for every workbook it holds.
 *
 * The text is split as IronCalc 0.9.1's lexer splits it (`expressions/lexer/mod.rs`): strings,
 * quoted sheet names and structured references are leaves, and every other bracket is read
 * through, as a LAMBDA's optional parameter `[h]` or its body `[…]` is. Names are told apart as its
 * parser tells them (`expressions/parser/mod.rs:862-1017`, `parser/lambda.rs`): `_xlfn.` and
 * `_xlfn._xlws.` come off a function's name, `_xlpm.` off a variable's, and `_xlop.` off a LAMBDA
 * parameter's; a LET variable and a parameter match their uses exactly, case and all, and a call
 * also in lowercase, as IronCalc writes it back; a defined name matches in any case.
 *
 * - Each operator character counts one level, so a run never counts less than its tree.
 * - A group counts its weight, a function's or a call's or plain parentheses', plus the largest of
 *   its arguments: the operators in one plus its largest group, at least a leaf.
 * - IronCalc writes a formula back, and parses that text again, on every structural edit
 *   (`new_empty.rs` `rename_sheet_by_index`, `reset_parsed_structures`). The writing drops
 *   parentheses (`parser/stringify.rs:726-822`), so a run also counts the operators of every plain
 *   group in it, and calls a name it read as no function in lowercase less `_xlpm.`, which can read
 *   as a function next time (`parser/stringify.rs:918-919`, `parser/mod.rs:964-989`), so each such
 *   reading is measured too. It writes any other name it read as no defined name less `_xlpm.`,
 *   which can read as one next time (`parser/mod.rs:1005-1017`), so such a name, a LET variable's
 *   or a LAMBDA call's included, also adds what that defined name adds.
 * - A formula that holds LAMBDA, or calls a defined name or a LET variable's LAMBDA, takes the sum
 *   of every weight in it plus each call's own bound instead: without recursion no text is
 *   evaluated twice on one path more often than it is called.
 * - Unbounded: nesting past Excel's limit, a call through a LAMBDA parameter or a LET variable that
 *   holds no LAMBDA, a call on anything but a LAMBDA written in place, a lambda slot of MAP,
 *   REDUCE, SCAN, BYROW, BYCOL or MAKEARRAY holding anything but a written LAMBDA, a variable or a
 *   defined name, a LET variable used in its own value, and names that reach themselves or chain
 *   past [`MAX_NAME_CHAIN`]. */

/** The deepest formula the browser's engine takes: `BROWSER_FORMULA_DEPTH` in depth.rs. */
export const BROWSER_FORMULA_DEPTH = 400
/** Excel's limit on parentheses and braces nested in one formula, which the server holds files to. */
export const MAX_NESTING = 64
/** The longest chain of defined names calling one another: `MAX_LAMBDA_NAME_CHAIN` in depth.rs. */
export const MAX_NAME_CHAIN = 64

const OPERATOR_WEIGHT = 1
const LEAF_WEIGHT = 2
const PARENTHESES_WEIGHT = 2
const CALL_WEIGHT = 8
const FORMULA_START = "="
const OPERATORS = new Set("+-*/^&=<>%@#:")
/** How IronCalc's lexer starts and goes on with a name (lexer/mod.rs:326-339,628-641), and the
 * `$` and `!` of the reference it may turn out to be (lexer/mod.rs:345-352). */
const IDENTIFIER_START = /[\p{Alphabetic}_$]/u
const IDENTIFIER = /[\p{Alphabetic}\p{N}_.$!]/u
const WHITESPACE = /\p{White_Space}/u
const STRING_QUOTE = '"'
const SHEET_QUOTE = "'"
const BRACKET_OPEN = "["
const BRACKET_CLOSE = "]"
const ARRAY_OPEN = "{"
const DIGIT = /[0-9]/
const EXPONENT = new Set(["e", "E"])
const EXPONENT_SIGNS = new Set(["+", "-"])
/** The most times a name a call spells is read again, as IronCalc writes it back and parses it,
 * before it has to settle: `MAX_WRITE_BACKS` in depth.rs. */
const MAX_WRITE_BACKS = 8
const SEPARATORS = new Set([",", ";"])
const OPENS = new Set(["(", ARRAY_OPEN])
const CLOSES = new Set([")", "}"])
const COLUMN_RANGE = ":"
const COLUMN_ESCAPE = "'"
/** Where IronCalc's lexer ends a column name written without brackets (structured_references.rs:54-59). */
const UNBRACKETED_COLUMN_END = ")"
const SPECIFIER_START = "#"
/** What IronCalc's lexer reads as the table's name alone, which may be a defined name
 * (structured_references.rs:120-124). */
const WHOLE_TABLE = "[]"
/** What IronCalc's lexer takes after `Table[` or `Table[[` as a specifier (lexer/structured_references.rs:20-50). */
const TABLE_SPECIFIERS = ["#This Row]", "#All]", "#Data]", "#Headers]", "#Totals]"]
/** A name IronCalc's lexer can read a table's name from: no reference, no boolean (utils/mod.rs:211-247). */
const TABLE_NAME = /^[A-Za-z_\\][\p{Alphabetic}\p{N}_.]*$/u
const A1_REFERENCE = /^([A-Z]{1,3})(\d+)$/
/** A name IronCalc's lexer reads as a cell once it parses a formula written back in R1C1
 * (lexer/ranges.rs:239-310). */
const R1C1_REFERENCE = /^R\d+C\d+$/i
const COLUMN_LETTERS = 26
const COLUMN_BASE = "A".charCodeAt(0) - 1
const LAST_COLUMN = 16_384
const LAST_ROW = 1_048_576
const BOOLEANS = new Set(["TRUE", "FALSE"])
/** The prefixes IronCalc's parser takes off a function's name before it looks it up, each tried alone. */
const FUNCTION_PREFIXES = ["_xlfn._xlws.", "_xlfn."]
const VARIABLE_PREFIX = "_xlpm."
/** What IronCalc's lexer reads a name holding as a reference rather than a name (lexer/mod.rs:345-352). */
const REFERENCE_MARKS = ["$", "!"]
const OPTIONAL_PREFIX = "_xlop."
/** The one name IronCalc's parser reads as a LAMBDA it parses itself, with its parameters and body. */
const LAMBDA_FILE_NAME = "_xlfn.LAMBDA"
const LAMBDA = "LAMBDA"
const LET = "LET"
/** The functions whose last argument is a LAMBDA they call. */
const LAMBDA_SLOT = new Set(["MAP", "REDUCE", "SCAN", "BYROW", "BYCOL", "MAKEARRAY"])
/** What a group opened right after `)` calls: what that parenthesis closed. */
const CALL_ON_GROUP = ")"
const PARENTHESES = ""

export const NESTED_PAST = `it nests parentheses and braces more than ${MAX_NESTING} levels deep`
const CALLS_A_PARAMETER = "it calls a LAMBDA parameter, which can make it call itself"
const CALLS_A_VALUE = "it calls a LET variable that holds no LAMBDA written in place"
const CALLS_A_RESULT = "it calls the result of something other than a LAMBDA written in place"
const OPEN_SLOT = "a function in it takes something other than a written or named LAMBDA to call"
export const OWN_VALUE = "it uses a LET variable in that variable's own value"
const NAME_CYCLE = `its defined names call one another in a cycle, or in a chain of more than ${MAX_NAME_CHAIN}`

type Token = { kind: "op" | "close" | "sep" | "leaf" } | { kind: "ident"; name: string } | { kind: "open"; fn: string; called: boolean }
type Item = Token | Group
interface Group {
  fn: string
  args: Item[][]
  root?: boolean
}
/** What a name in scope is bound to, by the exact name IronCalc binds. */
type Binding = { kind: "parameter" | "pending" | "value" } | { kind: "lambda"; bound: number }
type Scope = ReadonlyMap<string, Binding>
/** What a group calls, as IronCalc's parser reads its name. */
type Kind = "lambda" | "file-lambda" | "let" | "slot" | "call" | "parentheses" | "call-on-group"
/** A defined name's bound by its name in any case, null for no defined name and `Infinity` for one
 * that reaches itself or chains too far, and the chain it starts noted for the formula that called it. */
type Named = (name: string) => number | null

const PARAMETER: Binding = { kind: "parameter" }
const PENDING: Binding = { kind: "pending" }
const VALUE: Binding = { kind: "value" }

/** A formula's bound, `Infinity` with why when it can recurse or nests past Excel's limit. */
export interface Estimate {
  depth: number
  unbounded: string | null
}

class Unbounded extends Error {}

/** How IronCalc compares defined names: in lowercase (model.rs:777-785). */
const nameKey = (name: string) => name.toLowerCase()

const trimAll = (text: string, prefix: string) => {
  let trimmed = text
  while (trimmed.startsWith(prefix)) trimmed = trimmed.slice(prefix.length)
  return trimmed
}

/** The name IronCalc's parser gives a variable spelled `raw`, as a LET declares or a formula uses it. */
const variableName = (raw: string) => trimAll(raw, VARIABLE_PREFIX)

/** The names a call spelled `raw` is read by: as IronCalc's parser reads it, and as it reads it
 * again once IronCalc wrote the formula back, in lowercase (parser/stringify.rs:918-919,
 * parser/mod.rs:986), which is what the browser's engine reads after a save. */
const callNames = (raw: string) => [variableName(raw), variableName(variableName(raw).toLowerCase())]

/** The function `raw` names, as IronCalc's parser looks it up (parser/mod.rs:964-984,
 * functions/mod.rs:568-576), or null for none this cares about. */
function builtin(raw: string): string | null {
  for (const prefix of FUNCTION_PREFIXES) {
    const name = trimAll(raw, prefix).toUpperCase()
    if (name === LAMBDA || name === LET || LAMBDA_SLOT.has(name)) return name
  }
  return null
}

/** Whether IronCalc's parser reads a call spelled `raw` as a LAMBDA it parses itself. */
const parsedLambda = (raw: string) => raw === LAMBDA_FILE_NAME || raw.toUpperCase() === LAMBDA

/** How IronCalc reads a call spelled `raw` each time it writes the formula back and parses it
 * again, first as typed, until the text settles: a function it knows is written by its own name,
 * and a LAMBDA a file wrote as one as the LAMBDA it parses itself; any other name is written in
 * lowercase less `_xlpm.` (parser/mod.rs:985-988, parser/stringify.rs:918-929). Past
 * [`MAX_WRITE_BACKS`] the last reading stands. */
function readings(raw: string): string[] {
  const read = [raw]
  for (let written = 0; written < MAX_WRITE_BACKS; written++) {
    const spelled = read[read.length - 1]
    if (parsedLambda(spelled)) break
    const known = builtin(spelled)
    const next = known ?? trimAll(spelled, VARIABLE_PREFIX).toLowerCase()
    if (next === spelled) break
    read.push(next)
    if (known !== null && known !== LAMBDA) break
  }
  return read
}

function kindOf(group: Group): Kind {
  const { fn } = group
  if (group.root || fn === PARENTHESES) return "parentheses"
  if (fn === CALL_ON_GROUP) return "call-on-group"
  if (parsedLambda(fn)) return "lambda"
  switch (builtin(fn)) {
    case LAMBDA:
      return "file-lambda"
    case LET:
      return "let"
    case null:
      return "call"
    default:
      return "slot"
  }
}

/** The name a LAMBDA parameter spelled `raw` binds: `_xlop.` comes off it once, and for a LAMBDA a
 * file wrote as a function, `_xlpm.` instead (parser/lambda.rs:60-75, functions/logical/lambda.rs:131-142). */
function parameterName(raw: string, kind: Kind): string {
  const name = variableName(raw)
  if (name.startsWith(OPTIONAL_PREFIX)) return name.slice(OPTIONAL_PREFIX.length)
  if (kind === "file-lambda" && name.startsWith(VARIABLE_PREFIX)) return name.slice(VARIABLE_PREFIX.length)
  return name
}

/** Whether `chars`, a formula's characters, hold `token` from `at`. */
const holds = (chars: readonly string[], token: string, at: number) => [...token].every((char, offset) => chars[at + offset] === char)

/** Where the column reference IronCalc's lexer reads from `at` ends, or null where it fails
 * (lexer/structured_references.rs:52-91). */
function columnEnd(chars: readonly string[], at: number): number | null {
  let position = at
  while (position < chars.length && WHITESPACE.test(chars[position])) position++
  const bracketed = chars[position] === BRACKET_OPEN
  if (bracketed) position++
  const end = bracketed ? BRACKET_CLOSE : UNBRACKETED_COLUMN_END
  while (position < chars.length && chars[position] !== end) {
    position++
    if (chars[position - 1] === COLUMN_ESCAPE) {
      if (position === chars.length) return null
      position++
    }
  }
  return bracketed ? position + 1 : position
}

/** Where `token`, skipping whitespace from `at` as IronCalc's lexer does, ends, or null where the
 * text holds no such token there. */
function tokenEnd(chars: readonly string[], at: number, token: string): number | null {
  let position = at
  while (position < chars.length && WHITESPACE.test(chars[position])) position++
  return holds(chars, token, position) ? position + token.length : null
}

/** Where the structured reference opened by the `[` at `at`, right after a table's name, ends as
 * IronCalc's lexer reads it (lexer/structured_references.rs:117-187), or null where it reads none. */
function structuredEnd(chars: readonly string[], at: number): number | null {
  const specifier = (position: number) => TABLE_SPECIFIERS.find((name) => holds(chars, name, position))
  const next = chars[at + 1]
  if (holds(chars, WHOLE_TABLE, at)) return at + WHOLE_TABLE.length
  if (next === SPECIFIER_START) {
    const found = specifier(at + 1)
    return found === undefined ? null : at + 1 + found.length
  }
  if (next !== BRACKET_OPEN) return columnEnd(chars, at)
  let position = at + 2
  if (chars[position] === SPECIFIER_START) {
    const found = specifier(position)
    if (found === undefined) return null
    position += found.length
    const comma = tokenEnd(chars, position, SEPARATORS.values().next().value!)
    if (comma !== null) {
      const opened = tokenEnd(chars, comma, BRACKET_OPEN)
      if (opened === null) return null
      position = opened
    } else if (tokenEnd(chars, position, BRACKET_CLOSE) !== null) return position
  }
  let end = columnEnd(chars, position - 1)
  if (end === null) return null
  if (chars[end] === COLUMN_RANGE) end = columnEnd(chars, end + 1)
  return end === null ? null : tokenEnd(chars, end, BRACKET_CLOSE)
}

/** Whether `upper`, a name in capitals, is a cell IronCalc's lexer reads as a reference
 * (utils/mod.rs:50-73,154-205). */
function cellReference(upper: string): boolean {
  const found = A1_REFERENCE.exec(upper)
  if (found === null) return false
  const [, column, row] = found
  const number = [...column].reduce((sum, letter) => sum * COLUMN_LETTERS + letter.charCodeAt(0) - COLUMN_BASE, 0)
  return number <= LAST_COLUMN && Number(row) >= 1 && Number(row) <= LAST_ROW
}

/** Whether IronCalc's lexer reads a `[` right after `name` as a structured reference to a table
 * (lexer/mod.rs:353-415): what it reads as a boolean or a cell is no table. */
const tableName = (name: string) => TABLE_NAME.test(name) && !BOOLEANS.has(name.toUpperCase()) && !cellReference(name.toUpperCase())

/** Where the digits from `at` and their exponent end, as IronCalc's lexer reads a number
 * (lexer/mod.rs:571-610). Its number also takes a decimal point and the digits after it, and may
 * start with the point (lexer/mod.rs:240-249). Here the point is skipped and the digits after it
 * read as a number of their own, which spans the same text, or, after a point that ends the digits
 * as in `1.E3`, reads the exponent as a name, which only counts more. */
function numberEnd(chars: readonly string[], at: number): number {
  let position = at
  const digits = () => {
    while (position < chars.length && DIGIT.test(chars[position])) position++
  }
  digits()
  const sign = chars[position + 1]
  if (position + 1 < chars.length && EXPONENT.has(chars[position]) && (EXPONENT_SIGNS.has(sign) || DIGIT.test(sign))) {
    position += 2
    digits()
  }
  return position
}

/** The tokens of `text`, read a code point at a time as IronCalc's lexer reads its characters
 * (lexer/mod.rs:327-360), so a name may hold any letter. */
function tokenize(text: string): Token[] {
  const chars = [...text]
  const tokens: Token[] = []
  let at = chars[0] === FORMULA_START ? 1 : 0
  const skipQuoted = (quote: string) => {
    at++
    while (at < chars.length && !(chars[at] === quote && chars[at + 1] !== quote)) at += chars[at] === quote ? 2 : 1
    at++
  }
  while (at < chars.length) {
    const char = chars[at]
    if (char === STRING_QUOTE || char === SHEET_QUOTE) {
      skipQuoted(char)
      tokens.push({ kind: "leaf" })
    } else if (OPENS.has(char)) {
      const previous = tokens.at(-1)
      const called = char !== ARRAY_OPEN && previous?.kind === "ident"
      if (called) tokens.pop()
      const fn = called ? previous.name : char !== ARRAY_OPEN && previous?.kind === "close" ? CALL_ON_GROUP : PARENTHESES
      tokens.push({ kind: "open", fn, called })
      at++
    } else if (CLOSES.has(char)) {
      tokens.push({ kind: "close" })
      at++
    } else if (SEPARATORS.has(char)) {
      tokens.push({ kind: "sep" })
      at++
    } else if (OPERATORS.has(char)) {
      tokens.push({ kind: "op" })
      at++
    } else if (DIGIT.test(char)) {
      at = numberEnd(chars, at)
      tokens.push({ kind: "leaf" })
    } else if (IDENTIFIER_START.test(char)) {
      const start = at
      while (at < chars.length && IDENTIFIER.test(chars[at])) at++
      const name = chars.slice(start, at).join("")
      const table = chars[at] === BRACKET_OPEN && tableName(name) ? structuredEnd(chars, at) : null
      if (table === null) tokens.push({ kind: "ident", name })
      else {
        tokens.push(table === at + WHOLE_TABLE.length ? { kind: "ident", name } : { kind: "leaf" })
        at = table
      }
    } else at++
  }
  return tokens
}

/** Whether IronCalc's lexer reads `text`, a name IronCalc wrote back less `_xlpm.`, as that one
 * name, where `1` reads as a number (parser/stringify.rs:975). */
function readsAsName(text: string): boolean {
  const [only, ...rest] = tokenize(text)
  return rest.length === 0 && only?.kind === "ident" && only.name === text
}

/** The groups of `tokens`, and how deep they nest, without recursion. IronCalc's parser ends a
 * formula with its first whole expression and drops the rest (parser/mod.rs:340-347), so a call
 * on anything but a LAMBDA written in place ends it there. */
function parse(tokens: Token[]): { root: Group; nesting: number } {
  const root: Group = { fn: PARENTHESES, args: [[]], root: true }
  const stack = [root]
  let nesting = 0
  for (const token of tokens) {
    const group = stack[stack.length - 1]
    if (token.kind === "open") {
      if (token.fn === CALL_ON_GROUP && stack.length === 1 && !isLambdaGroup(group.args[0].at(-1) ?? null)) break
      const child: Group = { fn: token.fn, args: [[]] }
      group.args[group.args.length - 1].push(child)
      stack.push(child)
      nesting = Math.max(nesting, stack.length - 1)
    } else if (token.kind === "close") {
      if (stack.length > 1) stack.pop()
    } else if (token.kind === "sep" && group.fn !== PARENTHESES && !group.root) group.args.push([])
    else group.args[group.args.length - 1].push(token.kind === "sep" ? { kind: "op" } : token)
  }
  return { root, nesting }
}

const isGroup = (item: Item): item is Group => "args" in item
/** Whether IronCalc's parser reads the name `raw` as a variable or a defined name, rather than a
 * reference or a boolean (lexer/mod.rs:345-415, parser/mod.rs:1005-1017). */
const namedValue = (raw: string) => !REFERENCE_MARKS.some((mark) => raw.includes(mark)) && !BOOLEANS.has(raw.toUpperCase()) && !cellReference(raw.toUpperCase())
const weight = (group: Group) => (group.fn === PARENTHESES ? PARENTHESES_WEIGHT : CALL_WEIGHT)
const loneName = (arg: Item[]) => {
  const [only] = arg
  return arg.length === 1 && !isGroup(only) && only.kind === "ident" ? only.name : null
}
const isLambdaGroup = (item: Item | null): item is Group => item !== null && isGroup(item) && ["lambda", "file-lambda"].includes(kindOf(item))
const isLambda = (arg: Item[]) => arg.length === 1 && isLambdaGroup(arg[0])
const holdsLambda = (group: Group): boolean => group.args.some((arg) => arg.some((item) => isLambdaGroup(item) || (isGroup(item) && holdsLambda(item))))

/** The deepest path through `group`, an argument at a time. */
function deepest(group: Group): number {
  let best = 0
  for (const arg of group.args) {
    let operators = 0
    let child = 0
    let previous = 0
    for (const item of arg) {
      if (isGroup(item)) {
        const value = weight(item) + deepest(item) + (item.fn === CALL_ON_GROUP ? previous : 0)
        child = Math.max(child, value)
        previous = value
      } else if (item.kind === "op") operators += OPERATOR_WEIGHT
    }
    best = Math.max(best, operators + Math.max(child, LEAF_WEIGHT))
  }
  return best
}

/** The operators of `arg` with those of each plain group in it, at any depth, and its deepest
 * other group, as IronCalc parses `arg` once it wrote it back without those parentheses. */
function run(arg: Item[]): { operators: number; child: number } {
  let operators = 0
  let child = 0
  let previous = 0
  for (const item of arg) {
    if (!isGroup(item)) {
      if (item.kind === "op") operators += OPERATOR_WEIGHT
      continue
    }
    if (item.fn === PARENTHESES) {
      let inside = 0
      for (const inner of item.args.map(run)) {
        operators += inner.operators
        child = Math.max(child, inner.child)
        inside = Math.max(inside, inner.operators + Math.max(inner.child, LEAF_WEIGHT))
      }
      previous = PARENTHESES_WEIGHT + inside
      continue
    }
    previous = weight(item) + flattened(item) + (item.fn === CALL_ON_GROUP ? previous : 0)
    child = Math.max(child, previous)
  }
  return { operators, child }
}

/** [`deepest`], once IronCalc wrote the formula back without its plain parentheses. */
function flattened(group: Group): number {
  let best = 0
  for (const arg of group.args) {
    const { operators, child } = run(arg)
    best = Math.max(best, operators + Math.max(child, LEAF_WEIGHT))
  }
  return best
}

/** Every weight in `group`, once. */
function total(group: Group): number {
  let sum = LEAF_WEIGHT
  for (const arg of group.args)
    for (const item of arg) {
      if (isGroup(item)) sum += weight(item) + total(item)
      else if (item.kind === "op") sum += OPERATOR_WEIGHT
    }
  return sum
}

/** Walks `group` in `scope`, throws [`Unbounded`] on a way to recur, and answers what its calls add
 * beyond its text: each defined name's bound, and each call's of a LET variable's LAMBDA. */
function walk(group: Group, scope: Scope, named: Named): number {
  let added = 0
  const reach = (name: string) => {
    const bound = named(name)
    if (bound === Infinity) throw new Unbounded(NAME_CYCLE)
    return bound ?? 0
  }
  /** What the name spelled `raw` adds as IronCalc reads it typed, and once it wrote it back less
   * `_xlpm.`, which can read as a defined name then (parser/mod.rs:1005-1017). */
  const reachRead = (raw: string) => Math.max(reach(raw), reach(variableName(raw)))
  const visit = (arg: Item[], inner: Scope) => {
    let previous: Item | null = null
    for (const item of arg) {
      if (isGroup(item)) {
        if (item.fn === CALL_ON_GROUP && !isLambdaGroup(previous)) throw new Unbounded(CALLS_A_RESULT)
        added += walk(item, inner, named)
      } else if (item.kind === "ident") {
        if (inner.get(variableName(item.name))?.kind === "pending") throw new Unbounded(OWN_VALUE)
        added += reachRead(item.name)
      }
      previous = item
    }
  }
  /** What calling the LAMBDA bound to `name` in `inner` adds, null for no name in scope, or why
   * it can be any LAMBDA. */
  const call = (name: string, inner: Scope, why: string): number | null => {
    const bound = inner.get(name)
    if (bound?.kind === "lambda") return bound.bound
    if (bound?.kind === "parameter") throw new Unbounded(why === OPEN_SLOT ? OPEN_SLOT : CALLS_A_PARAMETER)
    if (bound?.kind === "pending") throw new Unbounded(why === OPEN_SLOT ? OPEN_SLOT : OWN_VALUE)
    if (bound?.kind === "value") throw new Unbounded(why)
    return null
  }
  const kind = kindOf(group)
  const last = group.args.length - 1
  if (kind === "lambda" || kind === "file-lambda") {
    const inner = new Map(scope)
    for (const arg of group.args.slice(0, last)) {
      const name = loneName(arg)
      if (name !== null) inner.set(parameterName(name, kind), PARAMETER)
    }
    for (const arg of group.args) visit(arg, inner)
  } else if (kind === "let") {
    const inner = new Map(scope)
    for (let index = 0; index < last; index += 2) {
      const declared = loneName(group.args[index])
      if (declared === null) visit(group.args[index], inner)
      else added += reachRead(declared)
      // Bound though a defined name shares it: defined names come without their sheets, and IronCalc
      // reads a name defined for another sheet as no defined name (parser/mod.rs:429-441).
      const name = declared === null ? null : variableName(declared)
      const value = group.args[index + 1] ?? []
      const before = added
      visit(value, name === null ? inner : new Map(inner).set(name, PENDING))
      if (name === null) continue
      const [lambda] = value
      inner.set(name, isLambda(value) && isGroup(lambda) ? { kind: "lambda", bound: weight(lambda) + total(lambda) + added - before } : VALUE)
    }
    visit(group.args[last] ?? [], inner)
  } else {
    if (kind === "call") added += Math.max(...callNames(group.fn).map((name) => Math.max(call(name, scope, CALLS_A_VALUE) ?? 0, reach(name))))
    if (kind === "slot") {
      const slot = group.args[last]
      const name = loneName(slot)
      if (name === null || !namedValue(name)) {
        if (!isLambda(slot)) throw new Unbounded(OPEN_SLOT)
      } else {
        const variable = variableName(name)
        if (!namedValue(variable) || R1C1_REFERENCE.test(variable) || !readsAsName(variable)) throw new Unbounded(OPEN_SLOT)
        // IronCalc reads the name as spelled as a defined name before it takes `_xlpm.` off it for a
        // variable (parser/mod.rs:1005-1017), and the estimate can't tell which it finds.
        added += Math.max(call(variable, scope, OPEN_SLOT) ?? 0, reachRead(name))
      }
    }
    for (const arg of group.args) visit(arg, scope)
  }
  return added
}

/** The bound of `text`, a formula with or without its `=`, in a workbook whose defined names are
 * `names`, each a name, in any case, and its formula. A name defined in more than one scope takes
 * the deepest of its formulas. */
export function estimate(text: string, names: Iterable<readonly [string, string]> = []): Estimate {
  const formulas = new Map<string, string[]>()
  for (const [name, formula] of names) formulas.set(nameKey(name), [...(formulas.get(nameKey(name)) ?? []), formula])
  const measured = new Map<string, { bound: number; chain: number }>()
  const visiting = new Set<string>()
  /** The longest chain of names each formula being measured reached, innermost last. */
  const chains: number[] = []
  const named = (name: string): number | null => {
    const key = nameKey(name)
    const held = formulas.get(key)
    if (held === undefined) return null
    if (visiting.has(key) || visiting.size > MAX_NAME_CHAIN) return Infinity
    let known = measured.get(key)
    if (known === undefined) {
      visiting.add(key)
      const runs = held.map(run)
      visiting.delete(key)
      const chain = 1 + Math.max(...runs.map((one) => one.chain))
      known = { bound: chain > MAX_NAME_CHAIN ? Infinity : Math.max(...runs.map((one) => one.depth)), chain }
      measured.set(key, known)
    }
    chains[chains.length - 1] = Math.max(chains[chains.length - 1], known.chain)
    return known.bound
  }
  const run = (formula: string): Estimate & { chain: number } => {
    chains.push(0)
    const found = measure(formula)
    const chain = chains.pop()!
    if (found.unbounded === null && chain > MAX_NAME_CHAIN) return { depth: Infinity, unbounded: NAME_CYCLE, chain }
    return { ...found, chain }
  }
  const measureTokens = (tokens: Token[]): Estimate => {
    const { root, nesting } = parse(tokens)
    if (nesting > MAX_NESTING) return { depth: Infinity, unbounded: NESTED_PAST }
    try {
      const added = walk(root, new Map(), named)
      const summed = holdsLambda(root) || added > 0
      const plain = Math.max(deepest(root), flattened(root))
      return { depth: summed ? Math.max(plain, total(root) + added) : plain, unbounded: null }
    } catch (error) {
      if (!(error instanceof Unbounded)) throw error
      return { depth: Infinity, unbounded: error.message }
    }
  }
  /** The deepest of `formula` as typed and as each time IronCalc writes it back reads its calls. */
  const measure = (formula: string): Estimate => {
    const tokens = tokenize(formula)
    const spellings = tokens.map((token) => (token.kind === "open" && token.called ? readings(token.fn) : null))
    const forms = Math.max(1, ...spellings.map((read) => read?.length ?? 1))
    let deepestFound: Estimate = { depth: 0, unbounded: null }
    for (let form = 0; form < forms; form++) {
      const written = tokens.map((token, index) => {
        const read = spellings[index]
        return read === null || token.kind !== "open" ? token : { ...token, fn: read[Math.min(form, read.length - 1)] }
      })
      const found = measureTokens(written)
      if (found.unbounded !== null) return found
      if (found.depth > deepestFound.depth) deepestFound = found
    }
    return deepestFound
  }
  const { depth, unbounded } = run(text)
  return { depth, unbounded }
}

/** Why the browser's engine must not take `text` in a workbook whose defined names are `names`, as
 * a clause that follows "because", or null when it may. */
export function tooDeep(text: string, names: Iterable<readonly [string, string]> = []): string | null {
  const { depth, unbounded } = estimate(text, names)
  if (unbounded !== null) return unbounded
  return depth > BROWSER_FORMULA_DEPTH ? `it nests deeper than ${BROWSER_FORMULA_DEPTH} levels, more than the browser's spreadsheet engine takes` : null
}
