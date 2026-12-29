import { execFileSync } from "node:child_process"
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs"
import { SourceMap } from "node:module"
import { tmpdir } from "node:os"
import { join, relative, resolve } from "node:path"

const WEB = resolve(import.meta.dirname, "..")
const PLACE = /(?:https?:\/\/[^\s()]*\/)?([\w.-]+\.js):(\d+):(\d+)/g
const USAGE = `Finds the places a crash in the browser names, in the sources:

  bun scripts/where.ts < crash.txt

It takes what Copy details copied, or a stack from the console, and builds the web UI again,
so check out the commit the crashed build came from first.`

const stack = process.stdin.isTTY ? "" : await Bun.stdin.text()
const chunks = new Set([...stack.matchAll(PLACE)].map(([, chunk]) => chunk))
if (chunks.size === 0) {
  console.error(USAGE)
  process.exit(1)
}
const folder = mkdtempSync(join(tmpdir(), "caudra-where-"))
try {
  // Vite names the chunks otherwise when Bun runs it, so its command does, as in the build the browser loaded.
  execFileSync("bun", ["x", "--no-install", "vite", "build", "--sourcemap", "hidden", "--logLevel", "error", "--outDir", folder, "--emptyOutDir"], { cwd: WEB, stdio: ["ignore", "ignore", "inherit"] })
  const assets = join(folder, "assets")
  const maps = new Map([...chunks].flatMap((chunk): [string, SourceMap][] => {
    const map = join(assets, `${chunk}.map`)
    return existsSync(map) ? [[chunk, new SourceMap(JSON.parse(readFileSync(map, "utf8")))]] : []
  }))
  console.log(stack.replace(PLACE, (place, chunk: string, line: string, column: string) => {
    const found = maps.get(chunk)?.findEntry(Number(line) - 1, Number(column) - 1)
    if (!found || !("originalSource" in found)) return place
    return `${relative(WEB, resolve(assets, found.originalSource))}:${found.originalLine + 1}:${found.originalColumn + 1}`
  }))
  const unknown = [...chunks].filter((chunk) => !maps.has(chunk))
  if (unknown.length > 0) {
    console.error(`This checkout does not build ${unknown.join(", ")}. Check out the commit the crashed build came from.`)
    process.exitCode = 1
  }
} finally {
  rmSync(folder, { recursive: true, force: true })
}
