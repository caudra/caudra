/** A bound, from a formula's text alone, on the depth IronCalc's evaluation of it reaches in the
 * browser, in units of one `+` node, as `caudra-agent/src/code/sheet/depth.rs` measures it on
 * IronCalc's own parse. It may overestimate and never underestimates, which the shared vectors in
 * `caudra-agent/testdata/formula-depth.json` check. Past [`BROWSER_FORMULA_DEPTH`], or when the
 * formula can recurse, the browser's engine may run out of stack, which ends it for every workbook
 * it holds.
 *
 * - Each operator character counts one level, so a run never counts less than its tree.
 * - A group counts its weight, a function's or a call's or plain parentheses', plus the largest of
 *   its arguments: the operators in one plus its largest group, at least a leaf.
 * - A formula that holds LAMBDA, or names a defined name, takes the sum of every weight in it plus
 *   each name's own bound instead: without recursion no text is evaluated twice on one path.
 * - Unbounded: nesting past Excel's limit, a call through a LAMBDA parameter or on anything but a
 *   literal LAMBDA, a lambda slot of MAP, REDUCE, SCAN, BYROW, BYCOL or MAKEARRAY holding anything
 *   but a literal LAMBDA, a LET variable bound to one or a defined name, a LET variable whose
 *   LAMBDA uses it in its own value, and names that reach themselves or chain past
 *   [`MAX_NAME_CHAIN`]. */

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
const IDENTIFIER = /[A-Za-z0-9_.$\\]/
const SHEET_MARK = "!"
const STRING_QUOTE = '"'
const SHEET_QUOTE = "'"
const STRUCTURED_OPEN = "["
const STRUCTURED_CLOSE = "]"
const ARRAY_OPEN = "{"
const SEPARATORS = new Set([",", ";"])
const OPENS = new Set(["(", ARRAY_OPEN])
const CLOSES = new Set([")", "}"])
const LAMBDA = "LAMBDA"
const LET = "LET"
const LAMBDA_TEXT = /LAMBDA\s*\(/i
/** The functions whose last argument is a LAMBDA they call. */
const LAMBDA_SLOT = new Set(["MAP", "REDUCE", "SCAN", "BYROW", "BYCOL", "MAKEARRAY"])
/** What a group opened right after `)` calls: what that parenthesis closed. */
const CALL_ON_GROUP = ")"
const PARENTHESES = ""

const NESTED_PAST = `it nests parentheses and braces more than ${MAX_NESTING} levels deep`
const CALLS_A_PARAMETER = "it calls a LAMBDA parameter, which can make it call itself"
const CALLS_A_RESULT = "it calls the result of something other than a LAMBDA written in place"
const OPEN_SLOT = "a function in it takes something other than a written or named LAMBDA to call"
const OWN_VALUE = "it uses a LET variable in that variable's own value"
const NAME_CYCLE = `its defined names call one another in a cycle, or in a chain of more than ${MAX_NAME_CHAIN}`

type Token = { kind: "op" | "close" | "sep" | "leaf" } | { kind: "ident"; name: string } | { kind: "open"; fn: string }
type Item = Token | Group
interface Group {
  fn: string
  args: Item[][]
  root?: boolean
}
interface Scope {
  params: Set<string>
  lambdas: Set<string>
  pending: Set<string>
}

/** A formula's bound, `Infinity` with why when it can recurse or nests past Excel's limit. */
export interface Estimate {
  depth: number
  unbounded: string | null
}

class Unbounded extends Error {}

function tokenize(text: string): Token[] {
  const tokens: Token[] = []
  let at = text.startsWith(FORMULA_START) ? 1 : 0
  const skipQuoted = (quote: string) => {
    at++
    while (at < text.length && !(text[at] === quote && text[at + 1] !== quote)) at += text[at] === quote ? 2 : 1
    at++
  }
  while (at < text.length) {
    const char = text[at]
    if (char === STRING_QUOTE || char === SHEET_QUOTE) {
      skipQuoted(char)
      tokens.push({ kind: "leaf" })
    } else if (char === STRUCTURED_OPEN) {
      let open = 0
      do {
        if (text[at] === STRUCTURED_OPEN) open++
        else if (text[at] === STRUCTURED_CLOSE) open--
        at++
      } while (open > 0 && at < text.length)
      tokens.push({ kind: "leaf" })
    } else if (OPENS.has(char)) {
      const previous = tokens.at(-1)
      const called = char !== ARRAY_OPEN && previous?.kind === "ident"
      if (called) tokens.pop()
      const fn = called ? previous.name.toUpperCase() : char !== ARRAY_OPEN && previous?.kind === "close" ? CALL_ON_GROUP : PARENTHESES
      tokens.push({ kind: "open", fn })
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
    } else if (IDENTIFIER.test(char)) {
      const start = at
      while (at < text.length && (IDENTIFIER.test(text[at]) || text[at] === SHEET_MARK)) at++
      tokens.push({ kind: "ident", name: text.slice(start, at) })
    } else at++
  }
  return tokens
}

/** The groups of `tokens`, and how deep they nest, without recursion. */
function parse(tokens: Token[]): { root: Group; nesting: number } {
  const root: Group = { fn: PARENTHESES, args: [[]], root: true }
  const stack = [root]
  let nesting = 0
  for (const token of tokens) {
    const group = stack[stack.length - 1]
    if (token.kind === "open") {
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
const weight = (group: Group) => (group.fn === PARENTHESES ? PARENTHESES_WEIGHT : CALL_WEIGHT)
const loneName = (arg: Item[]) => {
  const [only] = arg
  return arg.length === 1 && !isGroup(only) && only.kind === "ident" ? only.name.toUpperCase() : null
}
const isLambda = (arg: Item[]) => arg.length === 1 && isGroup(arg[0]) && arg[0].fn === LAMBDA
const holdsLambda = (arg: Item[]): boolean => arg.some((item) => isGroup(item) && (item.fn === LAMBDA || item.args.some(holdsLambda)))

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

/** Walks `group` with the LAMBDA parameters and LET variables in `scope`, throws [`Unbounded`] on
 * a way to recur, and answers the bounds of the defined names it names, summed. `named` answers a
 * name's bound, null for no defined name and `Infinity` for one that reaches itself. */
function walk(group: Group, scope: Scope, named: (name: string) => number | null): number {
  let names = 0
  const { params, lambdas, pending } = scope
  const resolvable = (arg: Item[]) => {
    if (isLambda(arg)) return true
    const name = loneName(arg)
    if (name === null || params.has(name) || pending.has(name)) return false
    return lambdas.has(name) || named(name) !== null
  }
  const addName = (name: string) => {
    const bound = named(name)
    if (bound === Infinity) throw new Unbounded(NAME_CYCLE)
    if (bound !== null) names += bound
  }
  const visit = (arg: Item[], inner: Scope) => {
    let previous: Item | null = null
    for (const item of arg) {
      if (isGroup(item)) {
        if (item.fn === CALL_ON_GROUP && !(previous !== null && isGroup(previous) && previous.fn === LAMBDA)) throw new Unbounded(CALLS_A_RESULT)
        names += walk(item, inner, named)
      } else if (item.kind === "ident") {
        const name = item.name.toUpperCase()
        if (inner.pending.has(name)) throw new Unbounded(OWN_VALUE)
        if (!inner.params.has(name) && !inner.lambdas.has(name)) addName(name)
      }
      previous = item
    }
  }
  const fn = group.fn
  if (fn !== PARENTHESES && fn !== CALL_ON_GROUP && !group.root) {
    if (params.has(fn)) throw new Unbounded(CALLS_A_PARAMETER)
    if (pending.has(fn)) throw new Unbounded(OWN_VALUE)
    if (!lambdas.has(fn)) addName(fn)
    if (LAMBDA_SLOT.has(fn) && !resolvable(group.args[group.args.length - 1])) throw new Unbounded(OPEN_SLOT)
  }
  if (fn === LAMBDA) {
    const inner: Scope = { params: new Set(params), lambdas: new Set(lambdas), pending: new Set(pending) }
    for (const arg of group.args.slice(0, -1)) {
      const name = loneName(arg)
      if (name === null) continue
      inner.params.add(name)
      inner.lambdas.delete(name)
      inner.pending.delete(name)
    }
    for (const arg of group.args) visit(arg, inner)
  } else if (fn === LET) {
    const inner: Scope = { params: new Set(params), lambdas: new Set(lambdas), pending: new Set(pending) }
    const last = group.args.length - 1
    for (let index = 0; index < last; index += 2) {
      const name = loneName(group.args[index])
      const value = group.args[index + 1] ?? []
      const own = name !== null && holdsLambda(value) ? new Set([...inner.pending, name]) : inner.pending
      visit(value, { ...inner, pending: own })
      if (name === null) continue
      if (isLambda(value)) inner.lambdas.add(name)
      else inner.lambdas.delete(name)
      inner.params.delete(name)
      inner.pending.delete(name)
    }
    visit(group.args[last] ?? [], inner)
  } else for (const arg of group.args) visit(arg, scope)
  return names
}

/** The bound of `text`, a formula with or without its `=`, in a workbook whose defined names are
 * `names`, each a name, in any case, and its formula. */
export function estimate(text: string, names: Iterable<readonly [string, string]> = []): Estimate {
  const formulas = new Map<string, string[]>()
  for (const [name, formula] of names) formulas.set(name.toUpperCase(), [...(formulas.get(name.toUpperCase()) ?? []), formula])
  const bounds = new Map<string, number>()
  const visiting = new Set<string>()
  const named = (name: string): number | null => {
    const held = formulas.get(name)
    if (held === undefined) return null
    const known = bounds.get(name)
    if (known !== undefined) return known
    if (visiting.has(name) || visiting.size >= MAX_NAME_CHAIN) return Infinity
    visiting.add(name)
    const bound = Math.max(...held.map((formula) => run(formula).depth))
    visiting.delete(name)
    bounds.set(name, bound)
    return bound
  }
  const run = (formula: string): Estimate => {
    const { root, nesting } = parse(tokenize(formula))
    if (nesting > MAX_NESTING) return { depth: Infinity, unbounded: NESTED_PAST }
    try {
      const called = walk(root, { params: new Set(), lambdas: new Set(), pending: new Set() }, named)
      const summed = LAMBDA_TEXT.test(formula) || called > 0
      return { depth: summed ? Math.max(deepest(root), total(root) + called) : deepest(root), unbounded: null }
    } catch (error) {
      if (!(error instanceof Unbounded)) throw error
      return { depth: Infinity, unbounded: error.message }
    }
  }
  return run(text)
}

/** Why the browser's engine must not take `text` in a workbook whose defined names are `names`, as
 * a clause that follows "because", or null when it may. */
export function tooDeep(text: string, names: Iterable<readonly [string, string]> = []): string | null {
  const { depth, unbounded } = estimate(text, names)
  if (unbounded !== null) return unbounded
  return depth > BROWSER_FORMULA_DEPTH ? `it nests deeper than ${BROWSER_FORMULA_DEPTH} levels, more than the browser's spreadsheet engine takes` : null
}
