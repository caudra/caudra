// Excalidraw sizes text with canvas measureText. This measures the drawing fonts in headless Chromium the same
// way and writes the tables caudra-agent sizes drawing text with: each codepoint's advance and every pair's
// adjustment (kerning, ligatures, mark positioning), in font units. It also writes a corpus of strings measured
// with Excalidraw's font stacks, which bounds the tables' error.
// Usage, from caudra-serve/web after bun install: bun scripts/drawing/metrics.ts
import { createHash } from "node:crypto"
import { readdirSync, readFileSync, writeFileSync } from "node:fs"
import { chromium } from "@playwright/test"

import packageJson from "../../package.json"
import { formatJson } from "./json"
import { TextMeasurer, type Metrics, type MetricsFamily } from "./text-metrics"
import { readCoverage } from "./woff2"

const PACKAGE = "@excalidraw/excalidraw"
const WEB = new URL("../../", import.meta.url)
const PACKAGE_ROOT = new URL(`node_modules/${PACKAGE}/`, WEB)
const DRAWING = new URL("../../caudra-agent/src/code/drawing/", WEB)
const TABLES = new URL("text-metrics.json", DRAWING)
const CORPUS = new URL("testdata/metrics-corpus.json", DRAWING)
const LIBERATION = "fonts/Liberation/LiberationSans-Regular.woff2"
const SANS = "sans-serif, Segoe UI Emoji"
const MONO = "monospace, Segoe UI Emoji"
const PAIR_BATCH = 100
// Measured at one pixel per font unit, advances and adjustments are whole units up to Skia's float rounding.
const UNIT_TOLERANCE = 0.01
const COMBINING_MARK = /\p{M}/u
const CORPUS_SIZES = [16, 20, 28, 36]
const CORPUS_TEXTS = [
  "abcdefghijklmnopqrstuvwxyz", "ABCDEFGHIJKLMNOPQRSTUVWXYZ", "0123456789", ".,;:!?'\"()[]{}<>/\\|-_=+*&^%$#@~`",
  "Hello world", "API Gateway", "Database", "User clicks Submit", "Ünïcödé façade naïve Ærøskøbing",
  "Lorem ipsum dolor sit amet, consectetur adipiscing elit", "WAVE AVATAR Typography LT AV To", "1,234,567.89 USD",
  "snake_case_identifier()", "→ ← ↑ ↓ ✓ ✗ • …", "你好世界 中文标签", "日本語のテキスト", "Привет, мир", "Γειά σου κόσμε",
  "  two  spaces  ", "iiiiiiiiii", "WWWWWWWWWW", "mixed 中文 and Latin", "Load balancer", "Kubernetes cluster",
  "if (x > 0) { return y; }", "office affluent fjord", "Ta Te To Tr Tu Tw Ty Yo", "“Quoted” ‘text’ – dash — rule",
  "Straße, Œuvre, L’Hôpital", "x² + y² = z², 3×4 ≠ 12", "Queue → Worker → Store", "v1.2.3-rc.1 (2026-11-25)",
]

interface Source {
  name: string
  fontFamily: number
  fallbacks: string
  fonts: { file: string; path: URL }[]
}

const packageFonts = (directory: string, only?: string) =>
  readdirSync(new URL(`dist/prod/fonts/${directory}/`, PACKAGE_ROOT))
    .filter(name => name.endsWith(".woff2") && (only === undefined || name === only))
    .sort()
    .map(name => ({ file: `${PACKAGE}/dist/prod/fonts/${directory}/${name}`, path: new URL(`dist/prod/fonts/${directory}/${name}`, PACKAGE_ROOT) }))

// Names, ids, and fallbacks follow FONT_FAMILY and getFontFamilyString in @excalidraw/common. Helvetica (2) is a
// system font, which caudra-agent sizes with Liberation Sans, metric-compatible with Arial and Helvetica.
const SOURCES: Source[] = [
  { name: "Virgil", fontFamily: 1, fallbacks: SANS, fonts: packageFonts("Virgil") },
  { name: "Cascadia", fontFamily: 3, fallbacks: MONO, fonts: packageFonts("Cascadia") },
  { name: "Excalifont", fontFamily: 5, fallbacks: `Xiaolai, ${SANS}`, fonts: packageFonts("Excalifont") },
  { name: "Nunito", fontFamily: 6, fallbacks: SANS, fonts: packageFonts("Nunito") },
  { name: "Lilita One", fontFamily: 7, fallbacks: SANS, fonts: packageFonts("Lilita") },
  { name: "Comic Shanns", fontFamily: 8, fallbacks: MONO, fonts: packageFonts("ComicShanns") },
  { name: "Liberation Sans", fontFamily: 9, fallbacks: SANS, fonts: [{ file: `caudra-serve/web/${LIBERATION}`, path: new URL(LIBERATION, WEB) }] },
  { name: "Assistant", fontFamily: 10, fallbacks: SANS, fonts: packageFonts("Assistant", "Assistant-Regular.woff2") },
]

const installed = JSON.parse(readFileSync(new URL("package.json", PACKAGE_ROOT), "utf8")).version as string
const pinned = packageJson.dependencies[PACKAGE]
if (installed !== pinned) throw new Error(`node_modules has ${PACKAGE}@${installed}, but package.json pins ${pinned}: run bun install`)

const unicodeRange = (codepoints: number[]) => {
  const ranges: string[] = []
  for (let index = 0; index < codepoints.length; index++) {
    const first = codepoints[index]
    while (codepoints[index + 1] === codepoints[index] + 1) index++
    const last = codepoints[index]
    ranges.push(first === last ? `U+${first.toString(16)}` : `U+${first.toString(16)}-${last.toString(16)}`)
  }
  return ranges.join(",")
}

const loaded = SOURCES.map(source => {
  const fonts = source.fonts.map(font => {
    const bytes = readFileSync(font.path)
    return { ...font, bytes, sha256: createHash("sha256").update(bytes).digest("hex"), ...readCoverage(bytes) }
  })
  const unitsPerEm = new Set(fonts.map(font => font.unitsPerEm))
  if (unitsPerEm.size !== 1) throw new Error(`${source.name} mixes units per em: ${[...unitsPerEm].join(", ")}`)
  const codepoints = [...new Set(fonts.flatMap(font => font.codepoints))].sort((a, b) => a - b)
  return { ...source, fonts, unitsPerEm: fonts[0].unitsPerEm, codepoints }
})

const integral = (value: number, what: string) => {
  const rounded = Math.round(value)
  if (Math.abs(value - rounded) > UNIT_TOLERANCE) throw new Error(`${what} is ${value}, not a whole number of font units`)
  return rounded
}

// Without hinting, measureText reports the fonts' linear advances, as Chrome does on macOS and Windows. The
// headless shell otherwise hints them to whole pixels.
const browser = await chromium.launch({ args: ["--font-render-hinting=none"] })
const page = await browser.newPage()
await page.evaluate(async faces => {
  for (const face of faces) {
    const font = new FontFace(face.family, Uint8Array.from(atob(face.base64), c => c.charCodeAt(0)), { unicodeRange: face.unicodeRange })
    document.fonts.add(font)
    await font.load()
  }
}, loaded.flatMap(family => family.fonts.map(font => ({ family: family.name, base64: font.bytes.toString("base64"), unicodeRange: unicodeRange(font.codepoints) }))))

/**
 * Groups left codepoints whose adjustments match against every right codepoint into classes, then the right
 * codepoints whose adjustments match against every left class, as a font's class-based kerning does.
 */
function kerningClasses(rows: Map<number, Map<number, number>>) {
  const group = (entries: Map<number, Map<number, number>>) => {
    const classes = new Map<string, number[]>()
    for (const [codepoint, row] of [...entries].sort((a, b) => a[0] - b[0])) {
      const signature = JSON.stringify([...row].sort((a, b) => a[0] - b[0]))
      const members = classes.get(signature)
      if (members) members.push(codepoint)
      else classes.set(signature, [codepoint])
    }
    return [...classes.values()]
  }
  const indexOf = (classes: number[][]) => new Map(classes.flatMap((members, index) => members.map(codepoint => [codepoint, index] as const)))
  const leftClasses = group(rows)
  const leftClass = indexOf(leftClasses)
  const columns = new Map<number, Map<number, number>>()
  for (const [left, row] of rows) {
    for (const [right, adjustment] of row) {
      const column = columns.get(right) ?? new Map<number, number>()
      columns.set(right, column.set(leftClass.get(left)!, adjustment))
    }
  }
  const rightClasses = group(columns)
  const rightClass = indexOf(rightClasses)
  const kerning = leftClasses.map(([left]) => {
    const cells = new Map<number, number>()
    for (const [right, adjustment] of rows.get(left)!) cells.set(rightClass.get(right)!, adjustment)
    return [...cells].sort((a, b) => a[0] - b[0]).flat()
  })
  return { leftClasses, rightClasses, kerning }
}

const families: MetricsFamily[] = []
for (const family of loaded) {
  const font = `${family.unitsPerEm}px "${family.name}"`
  const measured: number[] = await page.evaluate(({ font, codepoints }) => {
    const context = document.createElement("canvas").getContext("2d")!
    context.font = font
    return codepoints.map(codepoint => context.measureText(String.fromCodePoint(codepoint)).width)
  }, { font, codepoints: family.codepoints })
  const advances = measured.map((width, index) => integral(width, `${family.name} U+${family.codepoints[index].toString(16)}`))
  // Combining marks stay out: what a mark adds to its base's cluster depends on both fonts, not on one pair.
  const kerned = family.codepoints.flatMap((codepoint, index) =>
    COMBINING_MARK.test(String.fromCodePoint(codepoint)) ? [] : [{ codepoint, width: measured[index] }])
  const rows = new Map<number, Map<number, number>>()
  for (let from = 0; from < kerned.length; from += PAIR_BATCH) {
    const found: number[][] = await page.evaluate(({ font, kerned, from, to, noise }) => {
      const context = document.createElement("canvas").getContext("2d")!
      context.font = font
      const found: number[][] = []
      for (const left of kerned.slice(from, to)) {
        const character = String.fromCodePoint(left.codepoint)
        for (const right of kerned) {
          const adjustment = context.measureText(character + String.fromCodePoint(right.codepoint)).width - left.width - right.width
          if (Math.abs(adjustment) > noise) found.push([left.codepoint, right.codepoint, adjustment])
        }
      }
      return found
    }, { font, kerned, from, to: from + PAIR_BATCH, noise: UNIT_TOLERANCE })
    for (const [left, right, adjustment] of found) {
      const row = rows.get(left) ?? new Map<number, number>()
      rows.set(left, row.set(right, integral(adjustment, `${family.name} U+${left.toString(16)} U+${right.toString(16)}`)))
    }
  }
  const runs: number[][] = []
  family.codepoints.forEach((codepoint, index) => {
    const run = runs.at(-1)
    if (run && run[0] + run.length - 1 === codepoint) run.push(advances[index])
    else runs.push([codepoint, advances[index]])
  })
  families.push({
    name: family.name,
    fontFamily: family.fontFamily,
    unitsPerEm: family.unitsPerEm,
    fonts: family.fonts.map(font => ({ file: font.file, sha256: font.sha256 })),
    advances: runs,
    ...kerningClasses(rows),
  })
}

const corpus = []
for (const family of loaded) {
  const widths: number[][] = await page.evaluate(({ stack, sizes, texts }) => {
    const context = document.createElement("canvas").getContext("2d")!
    return sizes.map(size => {
      context.font = `${size}px ${stack}`
      return texts.map(text => context.measureText(text).width)
    })
  }, { stack: `${family.name}, ${family.fallbacks}`, sizes: CORPUS_SIZES, texts: CORPUS_TEXTS })
  corpus.push({ name: family.name, widths })
}
const metrics: Metrics = { package: `${PACKAGE}@${installed}`, chromium: browser.version(), families }
await browser.close()

writeFileSync(TABLES, formatJson(metrics))
writeFileSync(CORPUS, formatJson({ sizes: CORPUS_SIZES, texts: CORPUS_TEXTS, families: corpus }))

const measurer = new TextMeasurer(metrics)
for (const family of corpus) {
  const worst = { covered: 0, fallback: 0 }
  family.widths.forEach((row, size) => row.forEach((expected, text) => {
    const error = Math.abs(measurer.lineWidth(CORPUS_TEXTS[text], family.name, CORPUS_SIZES[size]) - expected) / expected
    const kind = measurer.covers(CORPUS_TEXTS[text], family.name) ? "covered" : "fallback"
    worst[kind] = Math.max(worst[kind], error)
  }))
  const table = metrics.families.find(table => table.name === family.name)!
  const classes = `${table.leftClasses.length}×${table.rightClasses.length} kerning classes, ${table.kerning.flat().length / 2} pairs of them`
  console.log(`${family.name.padEnd(16)} ${classes}; max error ${(worst.covered * 100).toFixed(3)}% where its fonts draw every character, ${(worst.fallback * 100).toFixed(2)}% with system fallbacks`)
}
