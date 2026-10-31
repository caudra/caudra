import { readFileSync } from "node:fs"
import { gzipSync } from "node:zlib"

import budget from "../bundle-budget.json"

interface Chunk { file: string; isEntry?: boolean; imports?: string[]; css?: string[]; assets?: string[] }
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
for (const [key, chunk] of Object.entries(manifest)) if (chunk.isEntry) visit(key)
if (visited.size === 0) throw new Error("The build manifest has no entry chunk")
const bytes = [...files].reduce((total, path) => total + gzipSync(readFileSync(new URL(`../dist/${path}`, import.meta.url))).length, 0)
const maximum = budget.baselineInitialGzipBytes + budget.maxGrowthGzipBytes
console.log(`Initial chat assets: ${bytes} bytes gzip. Baseline: ${budget.baselineInitialGzipBytes}. Budget: ${maximum}.`)
if (bytes > maximum) throw new Error(`Initial chat assets exceed the gzip budget by ${bytes - maximum} bytes`)
