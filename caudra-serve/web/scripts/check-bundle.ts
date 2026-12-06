import { readdirSync, readFileSync } from "node:fs"
import { gzipSync } from "node:zlib"

import budget from "../bundle-budget.json"

const CHAT_ENTRY = "index.html"
const DOM_FRAME_BUNDLE = "dom-frame/replayer.js"
const APP_FRAME_MANIFEST = "app-frame/manifest.json"
/** What an app's frame loads before the app's own modules, gzip. */
const APP_FRAME_BUDGET = 100_000
const SCRIPT = /\.m?js$/
/** The CDN the Excalidraw package falls back to for fonts, which its patch removes. */
const FONT_CDN = "esm.sh"
const dist = new URL("../dist/", import.meta.url)
interface Chunk { file: string; imports?: string[]; css?: string[]; assets?: string[] }
const manifest: Record<string, Chunk> = JSON.parse(readFileSync(new URL("../dist/.vite/manifest.json", import.meta.url), "utf8"))
const files = new Set<string>(["theme.js"])
const visited = new Set<string>()
function visit(key: string) {
  if (visited.has(key)) return
  visited.add(key)
  const chunk = manifest[key]
  if (!chunk) throw new Error(`Missing manifest entry ${key}`)
  files.add(chunk.file)
  for (const file of [...chunk.css ?? [], ...chunk.assets ?? []]) files.add(file)
  for (const dependency of chunk.imports ?? []) visit(dependency)
}
visit(CHAT_ENTRY)
const bytes = [...files].reduce((total, path) => total + gzipSync(readFileSync(new URL(`../dist/${path}`, import.meta.url))).length, 0)
const maximum = budget.baselineInitialGzipBytes + budget.maxGrowthGzipBytes
console.log(`Initial chat assets: ${bytes} bytes gzip. Baseline: ${budget.baselineInitialGzipBytes}. Budget: ${maximum}.`)
const frame = readFileSync(new URL(`../dist/${DOM_FRAME_BUNDLE}`, import.meta.url))
console.log(`DOM frame (not loaded by chat): ${gzipSync(frame).length} bytes gzip.`)
if (bytes > maximum) throw new Error(`Initial chat assets exceed the gzip budget by ${bytes - maximum} bytes`)
const appFrame: { imports: Record<string, string>; mount: string; styles: string[]; files: string[] } = JSON.parse(readFileSync(new URL(APP_FRAME_MANIFEST, dist), "utf8"))
const appFrameDir = new URL("app-frame/", dist)
const appFrameBytes = readdirSync(appFrameDir)
  .filter((name) => SCRIPT.test(name) || name.endsWith(".css"))
  .reduce((total, name) => total + gzipSync(readFileSync(new URL(name, appFrameDir))).length, 0)
console.log(`App frame runtime (not loaded by chat): ${appFrameBytes} bytes gzip. Budget: ${APP_FRAME_BUDGET}.`)
if (appFrameBytes > APP_FRAME_BUDGET) throw new Error(`The app frame runtime exceeds its gzip budget by ${appFrameBytes - APP_FRAME_BUDGET} bytes`)
const unlisted = [...Object.values(appFrame.imports), appFrame.mount, ...appFrame.styles].filter((file) => !appFrame.files.includes(file))
if (unlisted.length > 0) throw new Error(`The app frame manifest leaves ${unlisted.join(", ")} out of its files`)
for (const file of appFrame.files) readFileSync(new URL(file, appFrameDir))
const offOrigin = readdirSync(dist, { recursive: true, encoding: "utf8" })
  .filter((path) => SCRIPT.test(path) && readFileSync(new URL(path, dist), "utf8").includes(FONT_CDN))
if (offOrigin.length > 0) throw new Error(`${offOrigin.join(", ")} name ${FONT_CDN}, the font CDN the Excalidraw patch removes. Update the patch.`)
