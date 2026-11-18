const CONFIG = "tsconfig.core.json"
/** Files whose presence means browser-only code reached the shared core,
 * often through a package that pulls the DOM types in itself. */
const BROWSER_ONLY = [/\/typescript\/lib\/lib\.dom\./, /\/react-dom\//, /\/@types\/bun\//]

const run = Bun.spawnSync(["node_modules/.bin/tsc", "--noEmit", "--listFiles", "-p", CONFIG], {
  cwd: new URL("..", import.meta.url).pathname,
})
const lines = run.stdout.toString().split("\n")
const files = lines.filter((line) => line.startsWith("/"))
const diagnostics = lines.filter((line) => line !== "" && !line.startsWith("/"))
if (run.exitCode !== 0) {
  console.error(diagnostics.join("\n"))
  throw new Error(`${CONFIG} does not type-check without the DOM`)
}
const leaked = files.filter((file) => BROWSER_ONLY.some((pattern) => pattern.test(file)))
if (leaked.length > 0) {
  throw new Error(`Browser-only types reached ${CONFIG}; run tsc -p ${CONFIG} --explainFiles to see which import brings them:\n${leaked.join("\n")}`)
}
console.log(`${CONFIG}: ${files.filter((file) => file.includes("/src/")).length} shared files, no DOM.`)
