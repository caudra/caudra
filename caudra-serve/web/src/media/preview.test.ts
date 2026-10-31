import { expect, test } from "bun:test"

import { parseDelimited, TABLE_BYTES, TABLE_COLUMNS, TABLE_ROWS } from "./delimited"
import { frameHeight, frameThemeSchema, THEME_COLORS } from "./frame-messages"
import { fileMedia, outputMedia, previewKind } from "./model"
import { boundedBlob } from "./resource"
import { inertSvg } from "./svg-markup"
import { sourceUrl } from "./client"

const HEIGHT = { type: "caudra:height", version: 1, height: 420 }
const THEME = {
  type: "caudra:theme",
  version: 1,
  theme: "dark",
  colors: Object.fromEntries(THEME_COLORS.map((key) => [key, "oklch(0.2 0 0)"]))
}

test.each([
  [{ filename: "report.CSV" }, "csv"],
  [{ filename: "report.tsv" }, "tsv"],
  [{ filename: "report.md", contentType: "text/plain; charset=utf-8" }, "markdown"],
  [{ filename: "report.bin", contentType: "image/svg+xml" }, "svg"],
  [{ declared: "image" as const, contentType: "image/svg+xml" }, "svg"],
  [{ filename: "not-an-image.png", contentType: "audio/wav" }, "audio"],
  [{ contentType: "video/webm" }, "video"],
  [{ filename: "song.M4A" }, "audio"],
  [{ filename: "report.pdf" }, "pdf"],
  [{ filename: "photo.avif" }, "image"],
  [{ declared: "html" as const, contentType: "text/plain" }, "html"],
  [{ filename: "constructor" }, null],
  [{ filename: "source.ts" }, null]
] as const)("selects a preview from %j", (input, expected) => {
  expect(previewKind(input)).toBe(expected)
})

test("saved and read previewable files attach chat media without executing HTML files", () => {
  expect(
    outputMedia({ WriteCode: { path: "results.csv", lines: [], byte_count: 0 } })[0]
  ).toMatchObject({ kind: "csv", source: { type: "file", path: "results.csv" } })
  expect(
    outputMedia({
      ReadCode: { path: "notes.md", lines: [], start_line: 1, total_lines: 0, instructions: null }
    })[0]
  ).toMatchObject({ kind: "markdown" })
  expect(fileMedia("page.html", { contentType: "text/html" })).toBeNull()
})

test("explicit worktree sources remain relative and preserve ignored-file access", () => {
  expect(
    sourceUrl({ type: "file", path: "ignored.csv", worktreeId: "tree", includeIgnored: true })
  ).toBe("/api/worktrees/tree/read?path=ignored.csv&include_ignored=true")
  expect(() => sourceUrl({ type: "file", path: "/outside.csv", worktreeId: "tree" })).toThrow()
})

test.each([",", "\t"] as const)(
  "parses quoted %s fields, CRLF, escaped quotes and embedded newlines",
  (delimiter) => {
    const table = parseDelimited(
      `\uFEFFName${delimiter}Notes\r\n"Ada${delimiter}Lovelace"${delimiter}"line one\nline ""two"""\r\nGrace${delimiter}\r\n`,
      delimiter
    )
    expect(table.headers).toEqual(["Name", "Notes"])
    expect(table.rows).toEqual([
      [`Ada${delimiter}Lovelace`, 'line one\nline "two"'],
      ["Grace", ""]
    ])
    expect(table.truncated).toBe(false)
  }
)

test.each(['a\n"broken', 'a\n"closed"junk', 'a\nun"quoted'])(
  "refuses malformed quotes in %j",
  (text) => {
    expect(() => parseDelimited(text, ",")).toThrow(/quoted field/)
  }
)

test("bounds row count and columns and never exposes a partial clipped row", () => {
  const table = parseDelimited(`a,b\n${"one,two\n".repeat(TABLE_ROWS + 50)}`, ",")
  expect(table.rows).toHaveLength(TABLE_ROWS)
  expect(table.truncated).toBe(true)
  const wide = parseDelimited(
    `${Array.from({ length: TABLE_COLUMNS + 1 }, () => "x").join(",")}\n`,
    ","
  )
  expect(wide.headers).toHaveLength(TABLE_COLUMNS)
  expect(wide.columnsCapped).toBe(true)
  expect(parseDelimited('a,b\n1,2\n"partial', ",", true).rows).toEqual([["1", "2"]])
  const huge = parseDelimited(`name\n${"é".repeat(TABLE_BYTES)}\n`, ",")
  expect(huge.truncated).toBe(true)
  expect(huge.rows).toEqual([])
})

test("empty, header-only, ragged and trailing empty fields remain readable", () => {
  expect(parseDelimited("", ",").rows).toEqual([])
  expect(parseDelimited("header", ",").headers).toEqual(["header"])
  expect(parseDelimited("a\n1,2,", ",")).toMatchObject({
    headers: ["a", "Column 2", "Column 3"],
    rows: [["1", "2", ""]]
  })
})

test("bounded downloads cancel the response rather than buffering an oversized file", async () => {
  const result = await boundedBlob(new Response("abcdef"), 4)
  expect(await result.blob.text()).toBe("abcd")
  expect(result.truncated).toBe(true)
  expect((await boundedBlob(new Response("abcd"), 4)).truncated).toBe(false)
})

test("frame height trusts only its opaque window and clamps valid finite messages", () => {
  const event = { source: window, origin: "null", data: HEIGHT }
  expect(frameHeight(event, window)).toBe(420)
  expect(frameHeight({ ...event, source: null }, window)).toBeNull()
  expect(frameHeight(event, null)).toBeNull()
  expect(frameHeight({ ...event, origin: location.origin }, window)).toBeNull()
  expect(frameHeight({ ...event, data: { ...HEIGHT, height: 1 } }, window)).toBe(200)
  expect(frameHeight({ ...event, data: { ...HEIGHT, height: 1e9 } }, window)).toBe(1200)
})

test.each([
  null,
  {},
  { ...HEIGHT, height: "420" },
  { ...HEIGHT, height: Infinity },
  { ...HEIGHT, height: NaN },
  { ...HEIGHT, height: -1 },
  { ...HEIGHT, extra: "data" },
  { ...HEIGHT, version: 2 }
])("ignores invalid frame height %j", (data) => {
  expect(frameHeight({ source: window, origin: "null", data }, window)).toBeNull()
})

test("theme messages contain only the documented theme and color keys", () => {
  expect(frameThemeSchema.safeParse(THEME).success).toBe(true)
  expect(frameThemeSchema.safeParse({ ...THEME, token: "secret" }).success).toBe(false)
  expect(
    frameThemeSchema.safeParse({
      ...THEME,
      colors: { ...THEME.colors, background: "url(https://external.invalid)" }
    }).success
  ).toBe(false)
  expect(
    frameThemeSchema.safeParse({ ...THEME, colors: { ...THEME.colors, token: "secret" } }).success
  ).toBe(false)
})

test("SVG's XML allow-list removes active content before browser parsing", () => {
  const text = `<svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)"><script>alert(1)</script><style>rect{fill:red}</style><foreignObject><iframe src="/api/info"/></foreignObject><image href="https://external.invalid"/><a href="javascript:alert(1)"><text>Unsafe</text></a><rect id="safe" width="40" fill="#fff" style="fill:red"/><use href="/api/info"/><use href="#safe"/><path fill="url(https://external.invalid)"/><text>&lt;script&gt;</text></svg>`
  expect(inertSvg(text)).toBe(
    '<svg><rect id="safe" width="40" fill="#fff"></rect><use></use><use href="#safe"></use><path></path><text>&lt;script&gt;</text></svg>'
  )
})

test.each([
  "<svg><g></svg>",
  "<!DOCTYPE svg><svg/>",
  "<svg>&undefined;</svg>",
  "<html/>",
  `<svg>${"<g>".repeat(256)}${"</g>".repeat(256)}</svg>`
])("refuses unsafe, malformed or over-complex XML", (text) => {
  expect(() => inertSvg(text)).toThrow()
})
