import { describe, expect, test } from "bun:test"
import { parser as javascript } from "@lezer/javascript"

import { emptySession, reduce } from "@/chat/reducer"
import type { ChatEvent, ChatSession } from "@/chat/types"
import { activeSessionDrafts, DRAFT_CELLS, DRAFT_COLUMNS, DRAFT_ROWS, DRAFT_SKELETONS, draftedAdds, draftedDrawings, draftedWrites, sessionDrafts, type DraftBook, type DraftedAdd, type DraftedWrite } from "./draft"

const parser = javascript.configure({ dialect: "ts" })
const PATH = "reports/budget.xlsx"
const OTHER_PATH = "reports/other.xlsx"
const ANCHOR = "Q1!A1"
const OTHER_ANCHOR = "Q2!B2"
const HANDLE = "book"
const CALL_ID = "code"
const SESSION = "s"
const AT_PATH = { path: PATH }
const IN_HANDLE = { variable: HANDLE }
const OPENED = `const ${HANDLE} = await sheet.open("${PATH}")\n`
const ESCAPED = ["\\x41\\u0042\\u{43}\\uD83D\\uDE00", "it\\'s\\\\", "\\0end", "a\\\nb"].join(",")
const NO_MORE = { rows: 0, columns: 0 }
const HIGH_SURROGATE = /[\ud800-\udbff]$/
const DRAWING_PATH = "docs/flow.excalidraw"
const FLOW = "flow"

function write(book: DraftBook, rows: string[][], complete = true, anchor = ANCHOR): DraftedWrite {
  return { book, anchor, rows, more: NO_MORE, complete }
}

function drafts(code: string): DraftedWrite[] {
  return draftedWrites(code, parser)
}

describe("draftedWrites", () => {
  test.each<[string, string, DraftedWrite[]]>([
    ["a path and a template grid", `await sheet.write("${PATH}", "${ANCHOR}", \`Item,Cost\nRent,1200\`)`, [write(AT_PATH, [["Item", "Cost"], ["Rent", "1200"]])]],
    ["a handle sheet.open bound", `${OPENED}await sheet.write(${HANDLE}, "${ANCHOR}", "a,b")`, [write(AT_PATH, [["a", "b"]])]],
    ["a handle sheet.create bound", `let ${HANDLE} = await sheet.create("${PATH}", { sheets: ["Q1"] })\nawait sheet.write(${HANDLE}, "${ANCHOR}", 'a')`, [write(AT_PATH, [["a"]])]],
    ["a typed handle", `const ${HANDLE}: Book = await sheet.open("${PATH}")\nawait sheet.write(${HANDLE}, "${ANCHOR}", "a")`, [write(AT_PATH, [["a"]])]],
    ["a handle bound in the same function", `async function fill() {\n  ${OPENED}  await sheet.write(${HANDLE}, "${ANCHOR}", "a")\n}`, [write(AT_PATH, [["a"]])]],
    ["a handle among other bindings", `const [a, b] = [1, 2], ${HANDLE} = await sheet.open("${PATH}")\nsheet.write(${HANDLE}, "${ANCHOR}", "a")`, [write(AT_PATH, [["a"]])]],
    [
      "each write, in order",
      `await sheet.write("${PATH}", "${ANCHOR}", "a")\nawait sheet.write("${OTHER_PATH}", "${OTHER_ANCHOR}", "b")`,
      [write(AT_PATH, [["a"]]), write({ path: OTHER_PATH }, [["b"]], true, OTHER_ANCHOR)],
    ],
    ["a handle no line binds", `await sheet.write(${HANDLE}, "${ANCHOR}", "a")`, [write(IN_HANDLE, [["a"]])]],
    ["a handle bound again", `let ${HANDLE} = await sheet.open("${PATH}")\n${HANDLE} = await sheet.open("${OTHER_PATH}")\nawait sheet.write(${HANDLE}, "${ANCHOR}", "a")`, [write(IN_HANDLE, [["a"]])]],
    ["a handle a loop shadows", `${OPENED}for (const ${HANDLE} of books) await sheet.write(${HANDLE}, "${ANCHOR}", "a")`, [write(IN_HANDLE, [["a"]])]],
    ["a handle a parameter shadows", `${OPENED}books.map((${HANDLE}) => sheet.write(${HANDLE}, "${ANCHOR}", "a"))`, [write(IN_HANDLE, [["a"]])]],
    ["a handle bound after the write", `await sheet.write(${HANDLE}, "${ANCHOR}", "a")\n${OPENED}`, [write(IN_HANDLE, [["a"]])]],
    ["a handle bound in a block the write is outside of", `{\n  ${OPENED}}\nawait sheet.write(${HANDLE}, "${ANCHOR}", "a")`, [write(IN_HANDLE, [["a"]])]],
    ["a handle another function returned", `const ${HANDLE} = await load("${PATH}")\nawait sheet.write(${HANDLE}, "${ANCHOR}", "a")`, [write(IN_HANDLE, [["a"]])]],
    ["a handle bound to a promise", `const ${HANDLE} = sheet.open("${PATH}")\nawait sheet.write(${HANDLE}, "${ANCHOR}", "a")`, [write(IN_HANDLE, [["a"]])]],
    ["a handle bound by var", `var ${HANDLE} = await sheet.open("${PATH}")\nawait sheet.write(${HANDLE}, "${ANCHOR}", "a")`, [write(IN_HANDLE, [["a"]])]],
    ["quoted cells holding commas, quotes and lines", `sheet.write("${PATH}", "${ANCHOR}", \`"Rent, office","say ""hi""","two\nlines"\`)`, [write(AT_PATH, [["Rent, office", 'say "hi"', "two\nlines"]])]],
    ["formulas holding commas", `sheet.write("${PATH}", "${ANCHOR}", "Total,=SUM(B2,B3),=IF(A1=\\"a,b\\",1,2)")`, [write(AT_PATH, [["Total", "=SUM(B2,B3)", '=IF(A1="a,b",1,2)']])]],
    ["a tab anywhere splitting every row by tabs", `sheet.write("${PATH}", "${ANCHOR}", "1,200\\nRent\\t1,200")`, [write(AT_PATH, [["1,200"], ["Rent", "1,200"]])]],
    ["a leading quote kept", `sheet.write("${PATH}", "${ANCHOR}", "'0042,x")`, [write(AT_PATH, [["'0042", "x"]])]],
    ["escapes", `sheet.write("${PATH}", "${ANCHOR}", "${ESCAPED}")`, [write(AT_PATH, [["ABC😀", "it's\\", "\0end", "ab"]])]],
    ["a template's line continuations", `sheet.write("${PATH}", "${ANCHOR}", \`a\\\r\nb,c\\\rd\`)`, [write(AT_PATH, [["ab", "cd"]])]],
    ["template escapes", String.raw`sheet.write("${PATH}", "${ANCHOR}", ` + "`\\`a\\${b}`)", [write(AT_PATH, [["`a${b}"]])]],
    ["a template's line endings as line feeds", `sheet.write("${PATH}", "${ANCHOR}", \`a\r\nb\rc\`)`, [write(AT_PATH, [["a"], ["b"], ["c"]])]],
    ["a no-substitution template as the path and anchor", `sheet.write(\`${PATH}\`, \`${ANCHOR}\`, "a")`, [write(AT_PATH, [["a"]])]],
    ["comments between the arguments", `sheet.write(/* where */ "${PATH}", // cell\n "${ANCHOR}", "a")`, [write(AT_PATH, [["a"]])]],
    ["optional chaining", `sheet?.write("${PATH}", "${ANCHOR}", "a")`, [write(AT_PATH, [["a"]])]],
    ["a trailing comma", `sheet.write("${PATH}", "${ANCHOR}", "a",)`, [write(AT_PATH, [["a"]])]],
  ])("%s", (_name, code, expected) => {
    expect(drafts(code)).toEqual(expected)
  })

  test.each<[string, string]>([
    ["a line comment", `// await sheet.write("${PATH}", "${ANCHOR}", "a")`],
    ["a block comment", `/* await sheet.write("${PATH}", "${ANCHOR}", "a") */`],
    ["a string", `const text = "sheet.write(\\"${PATH}\\", \\"${ANCHOR}\\", \\"a\\")"`],
    ["a template", `const text = \`sheet.write("${PATH}", "${ANCHOR}", "a")\``],
    ["another object's write", `sheets.write("${PATH}", "${ANCHOR}", "a")`],
    ["a member of something else's sheet", `report.sheet.write("${PATH}", "${ANCHOR}", "a")`],
    ["another member", `sheet.read("${PATH}", "${ANCHOR}", "a")`],
    ["a computed member", `sheet["write"]("${PATH}", "${ANCHOR}", "a")`],
    ["a sheet of the snippet's own", `const sheet = makeSheet()\nsheet.write("${PATH}", "${ANCHOR}", "a")`],
    ["an interpolation", `sheet.write("${PATH}", "${ANCHOR}", \`a,\${cost}\`)`],
    ["a concatenation", `sheet.write("${PATH}", "${ANCHOR}", "a,b\\n" + rows)`],
    ["a method on the grid", `sheet.write("${PATH}", "${ANCHOR}", \`a\`.trim())`],
    ["a tagged template", `sheet.write("${PATH}", "${ANCHOR}", String.raw\`a\`)`],
    ["a parenthesized grid", `sheet.write("${PATH}", "${ANCHOR}", ("a"))`],
    ["a grid in a variable", `sheet.write("${PATH}", "${ANCHOR}", grid)`],
    ["an anchor in a variable", `sheet.write("${PATH}", anchor, "a")`],
    ["a book that is neither a literal nor a variable", `sheet.write(books[0], "${ANCHOR}", "a")`],
    ["a fourth argument", `sheet.write("${PATH}", "${ANCHOR}", "a", options)`],
    ["a spread", `sheet.write(...args)`],
    ["a missing comma", `sheet.write("${PATH}" "${ANCHOR}", "a")`],
    ["a line break in a quoted string", `sheet.write("${PATH}", "${ANCHOR}", "a\nb")`],
    ["an invalid hex escape", String.raw`sheet.write("${PATH}", "${ANCHOR}", "\x4G")`],
    ["a code point past Unicode", String.raw`sheet.write("${PATH}", "${ANCHOR}", "\u{110000}")`],
    ["an empty code point", String.raw`sheet.write("${PATH}", "${ANCHOR}", "\u{}")`],
    ["a legacy octal escape", String.raw`sheet.write("${PATH}", "${ANCHOR}", "\101")`],
    ["a null escape a digit follows", String.raw`sheet.write("${PATH}", "${ANCHOR}", "\00")`],
    ["a syntax error between the arguments", `sheet.write("${PATH}", "${ANCHOR}" @, "a")`],
    ["a quoted cell that never closes", `sheet.write("${PATH}", "${ANCHOR}", '"open,x')`],
  ])("nothing is drafted from %s", (_name, code) => {
    expect(drafts(code)).toEqual([])
  })
})

describe("a snippet the model is still writing", () => {
  const call = `await sheet.write("${PATH}", "${ANCHOR}", `
  test.each<[string, string, DraftedWrite[]]>([
    ["no grid yet", call, []],
    ["a grid just opened", `${call}\``, [write(AT_PATH, [[""]], false)]],
    ["a grid's first rows", `${call}\`Item,Cost\nRent,12`, [write(AT_PATH, [["Item", "Cost"], ["Rent", "12"]], false)]],
    ["a quoted cell still open", `${call}"Item,\\"two\\nli`, [write(AT_PATH, [["Item", "two\nli"]], false)]],
    ["a lone backslash", `${call}"a,b\\`, [write(AT_PATH, [["a", "b"]], false)]],
    ["a hex escape cut short", `${call}"a,b\\x4`, [write(AT_PATH, [["a", "b"]], false)]],
    ["a unicode escape just started", `${call}"a,b\\u`, [write(AT_PATH, [["a", "b"]], false)]],
    ["a unicode escape cut short", `${call}"a,b\\u00`, [write(AT_PATH, [["a", "b"]], false)]],
    ["a code point escape cut short", `${call}"a,b\\u{1F60`, [write(AT_PATH, [["a", "b"]], false)]],
    ["a code point escape just opened", `${call}"a,b\\u{`, [write(AT_PATH, [["a", "b"]], false)]],
    ["half a surrogate pair", `${call}"a,b\\uD83D`, [write(AT_PATH, [["a", "b"]], false)]],
    ["half a surrogate pair, then a backslash", `${call}"a,b\\uD83D\\`, [write(AT_PATH, [["a", "b"]], false)]],
    ["a null escape that a digit may follow", `${call}"a,b\\0`, [write(AT_PATH, [["a", "b"]], false)]],
    ["a carriage return a line feed may follow", `${call}"a,b\\r`, [write(AT_PATH, [["a", "b"]], false)]],
    ["a dollar sign that may open an interpolation", `${call}\`a,b$`, [write(AT_PATH, [["a", "b"]], false)]],
    ["a line break in a quoted string", `${call}"a,b\n`, []],
    ["an interpolation just opened", `${call}\`a,b\${`, []],
    ["an anchor still open", `await sheet.write("${PATH}", "Q1!A`, []],
    ["a path still open", `await sheet.write("reports/bud`, []],
    ["a closed grid before the call closes", `${call}"a"`, [write(AT_PATH, [["a"]])]],
    ["a closed grid that a concatenation follows", `${call}"a" +`, []],
  ])("%s", (_name, code, expected) => {
    expect(drafts(code)).toEqual(expected)
  })

  test("every prefix of a snippet drafts only what the whole snippet writes, as a parse from scratch would", () => {
    const snippet = [
      `const ${HANDLE} = await sheet.create("${PATH}", { sheets: ["Q1"] })`,
      "const totals = { rent: 1200, power: [80, 95].reduce((sum, bill) => sum + bill, 0) }",
      "for (const [name, cost] of Object.entries(totals)) console.log(`${name}: ${cost}`)",
      `// await sheet.write(${HANDLE}, "Q9!A1", "not,this")`,
      String.raw`await sheet.write(${HANDLE}, "${ANCHOR}", ` + "`Item,Cost\\nRent \\x41,1200\\nSmile \\u{1F600},=SUM(B2,B3)\\nPair \\uD83D\\uDE00,\"a,b\"\\n`)",
      String.raw`await sheet.write('${OTHER_PATH}', '${OTHER_ANCHOR}', 'Name\tNote\nA\tit\'s')`,
    ].join("\n")
    const whole = drafts(snippet)
    expect(whole).toEqual([
      write(AT_PATH, [["Item", "Cost"], ["Rent A", "1200"], ["Smile 😀", "=SUM(B2,B3)"], ["Pair 😀", "a,b"]]),
      write({ path: OTHER_PATH }, [["Name", "Note"], ["A", "it's"]], true, OTHER_ANCHOR),
    ])
    for (let cut = 0; cut <= snippet.length; cut++) {
      const prefix = snippet.slice(0, cut)
      const partials = drafts(prefix)
      expect(partials).toEqual(draftedWrites(prefix, javascript.configure({ dialect: "ts" })))
      partials.forEach((partial, index) => {
        const final = whole[index]
        expect({ book: partial.book, anchor: partial.anchor }).toEqual({ book: final.book, anchor: final.anchor })
        if (partial.complete) expect(partial.rows).toEqual(final.rows)
        const last = partial.rows.length - 1
        expect(partial.rows.slice(0, last)).toEqual(final.rows.slice(0, last))
        const row = partial.rows[last]
        expect(row.slice(0, -1)).toEqual(final.rows[last].slice(0, row.length - 1))
        const cell = row[row.length - 1]
        expect(final.rows[last][row.length - 1].startsWith(cell)).toBe(true)
        expect(HIGH_SURROGATE.test(cell)).toBe(false)
      })
    }
  })
})

describe("a draft's bounds", () => {
  test.each<[string, number, number, number, DraftedWrite["more"]]>([
    ["rows past the row cap", DRAFT_ROWS + 7, 1, DRAFT_ROWS, { rows: 7, columns: 0 }],
    ["columns past the column cap", 2, DRAFT_COLUMNS + 3, 2, { rows: 0, columns: 3 }],
    ["rows past the cell cap", DRAFT_ROWS, DRAFT_COLUMNS, DRAFT_CELLS / DRAFT_COLUMNS, { rows: DRAFT_ROWS - DRAFT_CELLS / DRAFT_COLUMNS, columns: 0 }],
  ])("%s are counted, not kept", (_name, height, width, kept, more) => {
    const grid = Array.from({ length: height }, () => Array.from({ length: width }, () => "1").join(",")).join("\\n")
    const [drafted] = drafts(`sheet.write("${PATH}", "${ANCHOR}", "${grid}")`)
    expect(drafted.rows.length).toBe(kept)
    expect(Math.max(...drafted.rows.map((row) => row.length))).toBe(Math.min(width, DRAFT_COLUMNS))
    expect(drafted.more).toEqual(more)
  })

  test("a row past the kept ones counts the columns it holds past theirs", () => {
    const wider = ["1", "2", "3"]
    const grid = [...Array.from({ length: DRAFT_ROWS }, () => "1"), wider.join(",")].join("\\n")
    const [drafted] = drafts(`sheet.write("${PATH}", "${ANCHOR}", "${grid}")`)
    expect(drafted.more).toEqual({ rows: 1, columns: wider.length - 1 })
  })
})

describe("sessionDrafts", () => {
  const preview = (body: string) => ({ preview: null, size: null, body, roster: null, todos: null, patch: null, delegations: [], complete: false })
  const announced = (body: string, toolName = "code"): ChatEvent => ({
    type: "update",
    update: { sessionUpdate: "tool_call", toolCallId: CALL_ID, title: "", status: "pending", _meta: { caudra: { toolName, stage: "drafting", preview: preview(body) } } },
  })
  const update = (status: "pending" | "in_progress" | "failed", caudra: object): ChatEvent => ({
    type: "update",
    update: { sessionUpdate: "tool_call_update", toolCallId: CALL_ID, status, _meta: { caudra } },
  })
  const body = `${OPENED}await sheet.write(${HANDLE}, "${ANCHOR}", \`a,b`
  const session = (...events: ChatEvent[]): ChatSession => reduce(emptySession(SESSION, null), events)

  test("a code call the model writes drafts its writes, and the same session gives the same list", () => {
    const writing = session(announced(body))
    const found = sessionDrafts(writing, parser)
    expect(found).toEqual([{ key: `tool:${CALL_ID}`, drafting: true, writes: [write(AT_PATH, [["a", "b"]], false)] }])
    expect(sessionDrafts(writing, parser)).toBe(found)
  })

  test("the session the chat shows gives its drafts, and no session gives none", () => {
    const sessions = { [SESSION]: session(announced(body)) }
    expect(activeSessionDrafts({ sessions, activeSessionId: SESSION }, parser)).toBe(sessionDrafts(sessions[SESSION], parser))
    expect(activeSessionDrafts({ sessions, activeSessionId: null }, parser)).toEqual([])
  })

  test("a session that changes while it drafts nothing gives the same empty list", () => {
    const idle = session(announced("console.log(1)"))
    expect(sessionDrafts(reduce(idle, [update("in_progress", {})]), parser)).toBe(sessionDrafts(idle, parser))
  })

  test("a call that waits for approval still drafts, no longer as being written", () => {
    const waiting = session(announced(`${body}\`)`), update("pending", { stage: "awaitingApproval" }))
    expect(sessionDrafts(waiting, parser)).toEqual([{ key: `tool:${CALL_ID}`, drafting: false, writes: [write(AT_PATH, [["a", "b"]])] }])
  })

  test.each<[string, ChatEvent[]]>([
    ["starts running", [announced(body), update("in_progress", {})]],
    ["is cancelled", [announced(body), update("failed", { outcome: "cancelled" })]],
    ["is another tool's", [announced(body, "python_execution")]],
    ["writes no sheet", [announced("console.log(1)")]],
  ])("a call that %s drafts nothing", (_name, events) => {
    expect(sessionDrafts(session(...events), parser)).toEqual([])
  })
})

describe("draftedDrawings", () => {
  test.each<[string, string, string[]]>([
    ["an update naming the path", `await drawing.update("${DRAWING_PATH}", "check", { x: 40 })`, [DRAWING_PATH]],
    ["an add whose elements the model still writes", `await drawing.add('${DRAWING_PATH}', [{ type: "rect`, [DRAWING_PATH]],
    ["a delete through a const the help page binds", `const ${FLOW} = "${DRAWING_PATH}"\nawait drawing.delete(${FLOW}, ["a"])`, [DRAWING_PATH]],
    ["a create through a let", `let ${FLOW} = \`${DRAWING_PATH}\`\nawait drawing.create(${FLOW})`, [DRAWING_PATH]],
    ["a read", `await drawing.read("${DRAWING_PATH}")`, []],
    ["a path the model is still writing", `await drawing.update("docs/fl`, []],
    ["a path a template builds", `await drawing.update(\`docs/\${name}.excalidraw\`, "a", {})`, []],
    ["a variable set twice", `let ${FLOW} = "${DRAWING_PATH}"\n${FLOW} = "other.excalidraw"\nawait drawing.add(${FLOW}, [])`, []],
    ["a variable set after the call", `await drawing.add(${FLOW}, [])\nconst ${FLOW} = "${DRAWING_PATH}"`, []],
    ["a drawing the snippet defines itself", `const drawing = { update() {} }\nawait drawing.update("${DRAWING_PATH}", "a", {})`, []],
    ["another module's call", `await sheet.update("${DRAWING_PATH}", "a", {})`, []],
  ])("%s", (_name, code, paths) => {
    expect(draftedDrawings(code, parser)).toEqual(paths)
  })
})

describe("draftedAdds", () => {
  const ADD = `await drawing.add("${DRAWING_PATH}", [`
  const box = { type: "rectangle", id: "box", x: 0, y: 0 }
  const note = { type: "ellipse", id: "note", x: 200, y: -1 }
  const BOX = `{ type: "rectangle", id: "box", x: 0, y: 0 }`
  const NOTE = `{ type: 'ellipse', "id": \`note\`, x: 2_00, y: -1 }`

  function adds(code: string): DraftedAdd[] {
    return draftedAdds(code, parser)
  }

  test.each<[string, string, DraftedAdd[]]>([
    ["finished skeletons, without the one the model still writes", `${ADD}${BOX}, ${NOTE}, { type: "diam`, [{ path: DRAWING_PATH, skeletons: [box, note] }]],
    ["a skeleton cut where it still parses as a pattern", `${ADD}${BOX},\n  { ty`, [{ path: DRAWING_PATH, skeletons: [box] }]],
    ["a skeleton cut inside a nested object", `${ADD}${BOX}, { type: "ellipse", label: { text: "No`, [{ path: DRAWING_PATH, skeletons: [box] }]],
    ["each literal kind", `${ADD}{ type: "line", x: -1.5, y: +2e1, points: [[0, 0], [0x10, 1]], locked: false, link: null, 3: "three" }])`, [{ path: DRAWING_PATH, skeletons: [{ type: "line", x: -1.5, y: 20, points: [[0, 0], [16, 1]], locked: false, link: null, "3": "three" }] }]],
    ["a path a const binds", `const ${FLOW} = "${DRAWING_PATH}"\nawait drawing.add(${FLOW}, [${BOX}`, [{ path: DRAWING_PATH, skeletons: [box] }]],
    ["a path no line binds", `await drawing.add(target, [${BOX}`, [{ path: null, skeletons: [box] }]],
    ["the elements create starts with", `await drawing.create("${DRAWING_PATH}", { appState: { gridSize: 20 }, elements: [${BOX}, {`, [{ path: DRAWING_PATH, skeletons: [box] }]],
    ["entries that draw nothing left out", `${ADD}{ type: "delete", ids: ["old"] }, ${BOX}, { type: "cameraUpdate", x: 0, y: 0, width: 800, height: 600 }]`, [{ path: DRAWING_PATH, skeletons: [box] }]],
    ["an arrow end bound to an element only the drawing holds left unbound", `${ADD}${BOX}, { type: "arrow", start: { id: "box" }, end: { id: "elsewhere" }, endBinding: { elementId: "gone" } }]`, [{ path: DRAWING_PATH, skeletons: [box, { type: "arrow", start: { id: "box" } }] }]],
    ["no skeleton finished yet", `${ADD}{ type: "rect`, []],
    ["each call apart", `${ADD}${BOX}])\nawait drawing.add("other.excalidraw", [${NOTE}`, [{ path: DRAWING_PATH, skeletons: [box] }, { path: "other.excalidraw", skeletons: [note] }]],
  ])("%s", (_name, code, expected) => {
    expect(adds(code)).toEqual(expected)
  })

  test.each<[string, string]>([
    ["a spread entry", `${ADD}${BOX}, ...more, ${NOTE}]`],
    ["a spread field", `${ADD}{ ...base, id: "box" }, ${NOTE}]`],
    ["a name for an entry", `${ADD}${BOX}, shape, ${NOTE}]`],
    ["a name for a value", `${ADD}{ type: "rectangle", x: left }]`],
    ["a shorthand field", `${ADD}{ type: "rectangle", x }]`],
    ["a call for a value", `${ADD}{ type: "rectangle", x: offset(2) }]`],
    ["a computed key", `${ADD}{ type: "rectangle", [key]: 1 }]`],
    ["a template that interpolates", `${ADD}{ type: "text", text: \`Step \${n}\` }]`],
    ["a skeleton list that is no list", `await drawing.add("${DRAWING_PATH}", shapes)`],
    ["a snippet that defines its own drawing", `const drawing = fake\n${ADD}${BOX}]`],
  ])("withdraws a call whose list holds %s", (_name, code) => {
    expect(adds(code)).toEqual([])
  })

  test("takes at most the skeletons one call takes", () => {
    const many = Array.from({ length: DRAFT_SKELETONS + 1 }, (_, index) => `{ type: "rectangle", x: ${index} }`).join(", ")
    expect(adds(`${ADD}${many}]`)[0].skeletons).toHaveLength(DRAFT_SKELETONS)
  })
})
