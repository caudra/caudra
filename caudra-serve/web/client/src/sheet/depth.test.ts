import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import { BROWSER_FORMULA_DEPTH, estimate, MAX_NAME_CHAIN, MAX_NESTING, NESTED_PAST, OWN_VALUE, tooDeep } from "./depth"

/** Formulas with the depth `caudra-agent/src/code/sheet/depth.rs` finds on IronCalc's own parse:
 * written by hand, and generated there from a fixed seed. */
const SHARED_VECTORS = ["formula-depth.json", "formula-depth-generated.json"].map((file) => new URL(`../../../../../caudra-agent/testdata/${file}`, import.meta.url))
const UNBOUNDED = "unbounded"
/** A vector IronCalc fails to parse, which it never evaluates. */
const UNPARSED = "unparsed"
interface Vector {
  text: string
  names: Record<string, string>
  local?: Record<string, string>
  elsewhere?: Record<string, string>
  depth: number | typeof UNBOUNDED | typeof UNPARSED
}
const VECTORS: Vector[] = SHARED_VECTORS.flatMap((path) => JSON.parse(readFileSync(path, "utf8")))
/** Vectors IronCalc bounds that the estimate finds no bound for. It takes the defined names without
 * their sheets, so it binds a LET variable named as one, which IronCalc reads as that defined name
 * on a sheet it is defined for. */
const SHEET_BLIND = new Set(["=LET(Budget,1,MAP(A1:A2,Budget))"])
const RECURSING = "=LAMBDA(n,IF(n=0,0,1+X(n-1)))"

const sum = (terms: number) => `=${Array.from({ length: terms }, (_, index) => `A${index + 1}`).join("+")}`
const chain = (count: number): [string, string][] =>
  Array.from({ length: count }, (_, index) => [`L_${index + 1}`, `=LAMBDA(x,${index + 1 === count ? "x+1" : `L_${index + 2}(x)+1`})`])

describe("estimate", () => {
  test("never comes under the depth IronCalc's parse gives a shared vector, and finds a recursion where it finds one", () => {
    const apart = VECTORS.filter(({ text, names, local, elsewhere, depth }) => {
      if (depth === UNPARSED) return false
      const { depth: found, unbounded } = estimate(text, [names, local, elsewhere].flatMap((scope) => Object.entries(scope ?? {})))
      if (depth === UNBOUNDED) return found !== Infinity
      return found < depth || (found === Infinity && !(unbounded === NESTED_PAST && depth > BROWSER_FORMULA_DEPTH) && !SHEET_BLIND.has(text))
    })
    expect(apart.map(({ text, names }) => ({ text: text.slice(0, 120), names: Object.keys(names) }))).toEqual([])
  })

  test("reads a structured reference as one leaf, as IronCalc's lexer does, so a parenthesis in a column's name closes nothing", () => {
    expect(estimate("=IF(1,Table1[a)],IF(1,IF(1,1)))").depth).toBe(estimate("=IF(1,1,IF(1,IF(1,1)))").depth)
  })

  test("tells a LET variable used bare in its own value apart from the call it reaches", () => {
    expect(estimate("=LET(f,LAMBDA(n,LET(g,f,g(n-1))),f(5))").unbounded).toBe(OWN_VALUE)
  })

  test.each([
    ["a call of a parameter with itself", "=LET(f,LAMBDA(h,n,IF(n=0,0,1+h(h,n-1))),f(f,200))"],
    ["a LET variable called in its own value", "=LET(f,LAMBDA(n,IF(n=0,0,1+f(n-1))),f(1000))"],
    ["REDUCE calling a parameter", "=LET(f,LAMBDA(h,n,IF(n=0,0,1+REDUCE(h,n-1,h))),f(f,100))"],
    ["SCAN calling a parameter", "=LET(f,LAMBDA(h,n,IF(n=0,0,1+SCAN(h,n-1,h))),f(f,100))"],
    ["MAP calling its own variable", "=LET(f,LAMBDA(x,MAP(x,f)),f(1))"],
    ["BYROW calling a parameter", "=LET(g,LAMBDA(h,n,IF(n=0,0,1+INDEX(BYROW(n-1,LAMBDA(r,h(h,r))),1))),g(g,5))"],
    ["MAKEARRAY calling its own variable", "=LET(f,LAMBDA(r,c,IF(r=0,0,1+MAKEARRAY(r-1,1,f))),f(100,1))"],
    ["a call of a parenthesized parameter", "=LET(f,LAMBDA(h,n,IF(n=0,0,1+(h)(h,n-1))),f(f,5))"],
    ["parentheses nested past Excel's limit", `=${"(".repeat(MAX_NESTING + 1)}1${")".repeat(MAX_NESTING + 1)}`],
    ["a call IronCalc reads as LET once it wrote the formula back", "=_xlpm.LET(f,LAMBDA(n,IF(n=0,0,1+f(n-1))),f(200))"],
    ["MAP calling a reference", "=MAP(A1,A2)"],
  ])("finds no bound for %s", (_name, text) => {
    expect(estimate(text).depth).toBe(Infinity)
  })

  test.each<[string, string, [string, string][]]>([
    ["a name calling itself", "=X(5)", [["X", RECURSING]]],
    ["names calling each other", "=X(5)", [["X", "=LAMBDA(n,Y(n))"], ["Y", "=LAMBDA(n,X(n))"]]],
    ["a name in a lambda slot of its own formula", "=MAP(A1:A3,X)", [["X", "=LAMBDA(n,MAP(n,X))"]]],
    ["a chain of names past the limit", "=L_1(1)", chain(MAX_NAME_CHAIN + 1)],
  ])("finds no bound for %s", (_name, text, names) => {
    expect(estimate(text, names).depth).toBe(Infinity)
  })

  test.each([
    ["MAP with a written LAMBDA", "=SUM(MAP(A1:A2,LAMBDA(x,x*2)))"],
    ["MAP on a parameter", "=LAMBDA(x,MAP(x,LAMBDA(y,y*2)))(A1:A2)"],
    ["REDUCE with a written LAMBDA", "=REDUCE(0,A1:A2,LAMBDA(a,b,a+b))"],
    ["LET variables bound to LAMBDAs", "=LET(f,LAMBDA(x,x+1),g,LAMBDA(x,f(f(x))),g(1))"],
    ["VLOOKUP", '=IFERROR(VLOOKUP($A2,\'Price List\'!$A:$C,3,FALSE),"")'],
    ["INDEX and MATCH", "=INDEX(Data!B:B,MATCH(1,(Data!A:A=E2)*(Data!C:C>F2),0))"],
    ["text holding parentheses", '=CONCAT("((((",A1,")",")")'],
    ["a sum a term short of the bound, which a leaf's weight of two takes to it", sum(BROWSER_FORMULA_DEPTH - 1)],
  ])("lets %s in", (_name, text) => {
    expect(tooDeep(text)).toBeNull()
  })

  test("refuses a sum that IronCalc writes back past the bound without its parentheses", () => {
    expect(tooDeep(`=1${"+((((1+1)+1)+1)+1)".repeat(BROWSER_FORMULA_DEPTH / 4)}`)).not.toBeNull()
  })

  test("reads a name past the Basic Multilingual Plane as one name", () => {
    expect(estimate("=\u{1D453}(1)").depth).toBeGreaterThanOrEqual(estimate("=f(1)").depth)
  })

  test("refuses a sum one term past the bound", () => {
    expect(tooDeep(sum(BROWSER_FORMULA_DEPTH + 1))).not.toBeNull()
  })

  test("takes a name's depth into a formula that names it, in any case", () => {
    expect(tooDeep("=x+1", [["X", sum(BROWSER_FORMULA_DEPTH)]])).not.toBeNull()
  })

  test("reads a number's exponent as part of it, as IronCalc's lexer does, so it names nothing", () => {
    const deep: [string, string][] = ["e", "E"].map((name) => [name, sum(BROWSER_FORMULA_DEPTH)])
    expect(estimate("=1e+3+5E-2*1E0", deep)).toEqual(estimate("=1+5*1"))
  })
})
