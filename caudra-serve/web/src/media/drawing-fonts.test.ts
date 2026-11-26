import { expect, test } from "bun:test"
import { readdirSync, readFileSync } from "node:fs"

import { SERVED_CODE_POINTS } from "@/drawing/fonts"
import { readCoverage } from "../../scripts/drawing/woff2"
import { DRAWING_FONT_FOLDERS, LIBERATION_FOLDER } from "./drawing-fonts"

const WEB = new URL("../../", import.meta.url)
const DIST = new URL("node_modules/@excalidraw/excalidraw/dist/", WEB)
const COMMON = new URL("node_modules/@excalidraw/common/dist/dev/index.js", WEB)
const SHARED = new URL("../../caudra-agent/src/code/drawing/testdata/drawing-fonts.json", WEB)

type Runs = [number, number][]

const excalidraw = readdirSync(new URL("dev/", DIST))
  .filter((name) => name.endsWith(".js"))
  .map((name) => readFileSync(new URL(`dev/${name}`, DIST), "utf8"))
  .join("\n")
const common = readFileSync(COMMON, "utf8")

/** The block of the pin's source that declares `name` as a constant, its body between the brackets. */
function declared(source: string, name: string, open: string, close: string): string {
  const start = source.indexOf(`var ${name} = ${open}`)
  if (start < 0) throw new Error(`the pin declares no ${name}`)
  return source.slice(start, source.indexOf(`\n${close}`, start))
}

const fontFiles = new Map([...excalidraw.matchAll(/var (\w+) = "\.\/fonts\/([^/"]+)\/([^/"]+\.woff2)";/g)].map(([, name, folder, file]) => [name, { folder, file }]))
const googleRanges = new Map([...declared(common, "GOOGLE_FONTS_RANGES", "{", "}").matchAll(/(\w+): "([^"]+)"/g)].map(([, name, range]) => [name, range]))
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
 * web UI serves, or null when a face's file is one it does not serve. */
function servedCodes(family: string): Set<number> | null {
  const list = faceLists.get(family)
  if (list === undefined) return null
  const codes = new Set<number>()
  for (const [, uri, descriptors = ""] of declared(excalidraw, list, "[", "]").matchAll(/uri: (\w+)(?:,\s*descriptors: \{([^}]*)\})?/g)) {
    const font = fontFiles.get(uri)
    if (font === undefined || !DRAWING_FONT_FOLDERS.includes(font.folder)) return null
    const path = font.folder === LIBERATION_FOLDER ? new URL(`fonts/${LIBERATION_FOLDER}/${font.file}`, WEB) : new URL(`prod/fonts/${font.folder}/${font.file}`, DIST)
    const range = descriptors.match(/unicodeRange: (?:"([^"]*)"|GOOGLE_FONTS_RANGES\.(\w+))/)
    const within = range ? rangeCodes(range[1] ?? googleRanges.get(range[2]) ?? "") : null
    for (const code of readCoverage(readFileSync(path)).codepoints) if (within === null || within.has(code)) codes.add(code)
  }
  return codes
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

const pinned = Object.fromEntries(families.flatMap(({ name, id }) => {
  const codes = servedCodes(name)
  return codes ? [[String(id), runs(codes)]] : []
}))

test("the code points a drawing's text draws in the fonts the web UI serves are those the pin's faces hold", () => {
  expect(Object.keys(pinned).length).toBeGreaterThan(0)
  expect(JSON.parse(JSON.stringify(SERVED_CODE_POINTS))).toEqual(pinned)
  expect(JSON.parse(readFileSync(SHARED, "utf8"))).toEqual(pinned)
})
