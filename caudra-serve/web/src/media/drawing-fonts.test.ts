import { expect, test } from "bun:test"
import { readdirSync, readFileSync } from "node:fs"

import { SERVED_CODE_POINTS } from "@/drawing/fonts"
import { readCoverage } from "../../scripts/drawing/woff2"
import { DRAWING_FONT_FOLDERS, LIBERATION_FOLDER } from "./drawing-fonts"

const WEB = new URL("../../", import.meta.url)
const DIST = new URL("node_modules/@excalidraw/excalidraw/dist/", WEB)
const COMMON = new URL("node_modules/@excalidraw/common/dist/dev/index.js", WEB)
const SHARED = new URL("../../caudra-agent/src/code/drawing/testdata/drawing-fonts.json", WEB)

/** The descriptors a face may set besides its range, none of which narrows the code points it draws. */
const STYLE_DESCRIPTORS: ReadonlySet<string> = new Set(["weight", "style", "display"])
/** One face of a list, whole: its file, then its descriptors when it sets any, then the separator. */
const FACE = /\s*\{\s*uri: (\w+)(?:,\s*descriptors: \{([^{}]*)\})?\s*\}\s*(?:,|$)/y

type Runs = [number, number][]

const excalidraw = readdirSync(new URL("dev/", DIST))
  .filter((name) => name.endsWith(".js"))
  .map((name) => readFileSync(new URL(`dev/${name}`, DIST), "utf8"))
  .join("\n")
const common = readFileSync(COMMON, "utf8")

/** The block of the pin's source that declares `name` as a constant, its body between the brackets. */
function declared(source: string, name: string, open: string, close: string): string {
  const opening = `var ${name} = ${open}`
  const start = source.indexOf(opening)
  if (start < 0) throw new Error(`the pin declares no ${name}`)
  return source.slice(start + opening.length, source.indexOf(`\n${close}`, start))
}

const fontFiles = new Map([...excalidraw.matchAll(/var (\w+) = "\.\/fonts\/([^/"]+)\/([^/"]+\.woff2)";/g)].map(([, name, folder, file]) => [name, { folder, file }]))
const googleRanges = new Map([...declared(common, "GOOGLE_FONTS_RANGES", "{", "}").matchAll(/(\w+): "([^"]+)"/g)].map(([, name, range]) => [name, range]))
/** The names the pin's chunks import `GOOGLE_FONTS_RANGES` under. */
const googleRangeNames = new Set([...excalidraw.matchAll(/import \{ GOOGLE_FONTS_RANGES(?: as (\w+))? \} from "@excalidraw\/common";/g)].map(([, alias]) => alias ?? "GOOGLE_FONTS_RANGES"))
const faceLists = new Map([...excalidraw.matchAll(/init\("([^"]+)", \.\.\.(\w+)\);/g)].map(([, family, list]) => [family, list]))
const families = [...declared(common, "FONT_FAMILY", "{", "}").matchAll(/^\s*"?([\w ]+?)"?: (\d+),?$/gm)].map(([, name, id]) => ({ name, id: Number(id) }))

/** The code points a `unicode-range` holds. */
function rangeCodes(range: string): Set<number> {
  const codes = new Set<number>()
  for (const part of range.split(",")) {
    const [first, last = first] = part.trim().replace(/^U\+/i, "").split("-")
    for (let code = Number.parseInt(first, 16); code <= Number.parseInt(last, 16); code++) codes.add(code)
  }
  return codes
}

/** The code points the faces the pin declares for `family` hold within their ranges, in the files the
 * web UI serves, or null when a face's file is one it does not serve. Throws on a face or descriptor
 * it cannot read, so no face counts its whole file by mistake. */
function servedCodes(family: string): Set<number> | null {
  const list = faceLists.get(family)
  if (list === undefined) return null
  const codes = new Set<number>()
  for (const [uri, descriptors] of faces(family, declared(excalidraw, list, "[", "]"))) {
    const font = fontFiles.get(uri)
    if (font === undefined || !DRAWING_FONT_FOLDERS.includes(font.folder)) return null
    const path = font.folder === LIBERATION_FOLDER ? new URL(`fonts/${LIBERATION_FOLDER}/${font.file}`, WEB) : new URL(`prod/fonts/${font.folder}/${font.file}`, DIST)
    const within = unicodeRange(family, descriptors)
    for (const code of readCoverage(readFileSync(path)).codepoints) if (within === null || within.has(code)) codes.add(code)
  }
  return codes
}

/** The file and descriptors of each face in the `body` of `family`'s list. Throws unless the faces it
 * reads, each a whole declaration, make up the whole body. */
function faces(family: string, body: string): [string, string][] {
  const read: [string, string][] = []
  for (let at = 0; at < body.length; at = FACE.lastIndex) {
    FACE.lastIndex = at
    const face = FACE.exec(body)
    if (face === null) throw new Error(`a face of ${family} is not one the test reads: ${body.slice(at)}`)
    const [, uri, descriptors = ""] = face
    read.push([uri, descriptors.trim()])
  }
  return read
}

/** The code points a face's `descriptors` keep it to, or null when they set no range. */
function unicodeRange(family: string, descriptors: string): Set<number> | null {
  const entries = [...descriptors.matchAll(/(\w+): (?:"([^"]*)"|(\w+)\.(\w+))/g)]
  if (descriptors.replace(/(\w+): (?:"[^"]*"|\w+\.\w+)/g, "").replace(/[\s,]/g, "") !== "") throw new Error(`a face of ${family} has descriptors the test cannot read: ${descriptors}`)
  let range: Set<number> | null = null
  for (const [, key, text, holder, name] of entries) {
    if (key !== "unicodeRange") {
      if (!STYLE_DESCRIPTORS.has(key)) throw new Error(`a face of ${family} sets ${key}, which the test does not know`)
      continue
    }
    const named = holder === undefined ? text : googleRangeNames.has(holder) ? googleRanges.get(name) : undefined
    if (named === undefined) throw new Error(`a face of ${family} takes its range from ${holder}.${name}, which the test cannot resolve`)
    range = rangeCodes(named)
  }
  return range
}

function runs(codes: Set<number>): Runs {
  const all: Runs = []
  for (const code of [...codes].sort((a, b) => a - b)) {
    const last = all.at(-1)
    if (last && last[1] === code - 1) last[1] = code
    else all.push([code, code])
  }
  return all
}

test("the code points a drawing's text draws in the fonts the web UI serves are those the pin's faces hold", () => {
  const pinned = Object.fromEntries(families.flatMap(({ name, id }) => {
    const codes = servedCodes(name)
    return codes ? [[String(id), runs(codes)]] : []
  }))
  expect(Object.keys(pinned).length).toBeGreaterThan(0)
  expect(JSON.parse(JSON.stringify(SERVED_CODE_POINTS))).toEqual(pinned)
  expect(JSON.parse(readFileSync(SHARED, "utf8"))).toEqual(pinned)
})

test("a face's range resolves under any name the pin imports the shared ranges as", () => {
  expect(googleRangeNames).toEqual(new Set(["GOOGLE_FONTS_RANGES", "GOOGLE_FONTS_RANGES2"]))
  expect(unicodeRange("Nunito", 'unicodeRange: GOOGLE_FONTS_RANGES2.LATIN, weight: "500"')).toEqual(rangeCodes(googleRanges.get("LATIN") ?? ""))
  expect(unicodeRange("Virgil", 'unicodeRange: "U+41-42"')).toEqual(new Set([0x41, 0x42]))
  expect(unicodeRange("Virgil", 'weight: "400"')).toBeNull()
})

test.each([
  ["a range under a name the pin does not import", "unicodeRange: OTHER_RANGES.LATIN"],
  ["a range the shared ranges do not hold", "unicodeRange: GOOGLE_FONTS_RANGES2.KLINGON"],
  ["a range it cannot parse", "unicodeRange: ranges()"],
  ["a descriptor it does not know", 'featureSettings: "liga"'],
])("a face with %s fails the test", (_, descriptors) => {
  expect(() => unicodeRange("Nunito", descriptors)).toThrow()
})

test("the test reads each face of a list whole", () => {
  expect(faces("Nunito", "\n  {\n    uri: A\n  },\n  { uri: B, descriptors: { weight: \"500\" } }\n")).toEqual([["A", ""], ["B", 'weight: "500"']])
})

test.each([
  ["a file it cannot name", "{ uri: A }, { uri: `b` }"],
  ["descriptors held in a constant", "{ uri: A, descriptors: SOME_DESCRIPTOR }"],
  ["a key besides the file and descriptors", "{ uri: A, weight: \"500\" }"],
  ["nested descriptors", "{ uri: A, descriptors: { unicodeRange: { latin: true } } }"],
  ["a face it cannot find the end of", "{ uri: A"],
  ["text between faces", "{ uri: A }, spread, { uri: B }"],
])("a face list with %s fails the test", (_, body) => {
  expect(() => faces("Nunito", body)).toThrow()
})
