import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import { BROWSER_FORMULA_DEPTH, estimate, MAX_NAME_CHAIN, MAX_NESTING, tooDeep } from "./depth"

/** Formulas with the depth `caudra-agent/src/code/sheet/depth.rs` finds on IronCalc's own parse. */
const SHARED_VECTORS = new URL("../../../../../caudra-agent/testdata/formula-depth.json", import.meta.url)
const UNBOUNDED = "unbounded"
const VECTORS: { text: string; names: Record<string, string>; depth: number | typeof UNBOUNDED }[] = JSON.parse(readFileSync(SHARED_VECTORS, "utf8"))
const RECURSING = "=LAMBDA(n,IF(n=0,0,1+X(n-1)))"

const sum = (terms: number) => `=${Array.from({ length: terms }, (_, index) => `A${index + 1}`).join("+")}`
const chain = (count: number): [string, string][] =>
  Array.from({ length: count }, (_, index) => [`L_${index + 1}`, `=LAMBDA(x,${index + 1 === count ? "x+1" : `L_${index + 2}(x)+1`})`])

describe("estimate", () => {
  test("never comes under the depth IronCalc's parse gives a shared vector, and finds every recursion it finds", () => {
    const under = VECTORS.filter(({ text, names, depth }) => {
      const found = estimate(text, Object.entries(names)).depth
      return depth === UNBOUNDED ? found !== Infinity : found < depth
    })
    expect(under.map(({ text, names }) => ({ text: text.slice(0, 80), names: Object.keys(names) }))).toEqual([])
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

  test("refuses a sum one term past the bound", () => {
    expect(tooDeep(sum(BROWSER_FORMULA_DEPTH + 1))).not.toBeNull()
  })

  test("takes a name's depth into a formula that names it, in any case", () => {
    expect(tooDeep("=x+1", [["X", sum(BROWSER_FORMULA_DEPTH)]])).not.toBeNull()
  })
})
