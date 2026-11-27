const ENGINE_PARAM = "engine"
/** What a spreadsheet engine's glue is imported with to get a factory of engines in place of the
 * one engine it starts: each `engine()` holds its own wasm instance, so a trap in one leaves the
 * others running. */
export const ENGINE_QUERY = `?${ENGINE_PARAM}`
/** The module whose `guardedExports` guards each engine's wasm instance, and whose `sharedEngine`
 * runs the shared engine's free functions. */
const FAULTS_MODULE = "#web/media/sheet-faults"
/** Where the glue takes its wasm instance's exports, which every call of it goes through. */
const INSTANCE_EXPORTS = "wasm = instance.exports;"
const IMPORT_LINE = /^import\s.*$/
const EXPORTED_DECLARATION = /^export (var|let|const|class|function) (\w+)/
const EXPORT_LIST = /^export \{([^}]*)\};?$/
const EXPORT_ENTRY = /^(\w+)(?:\s+as\s+(\w+))?$/
const FUNCTION = "function"

/** The file a module id names, and whether its query asks for the engine factory. The dev server
 * adds a version of its own to the query of a module a prebundled dependency imports. */
export function engineId(id: string): { file: string; factory: boolean } {
  const [file, query = ""] = id.split("?", 2)
  return { file, factory: new URLSearchParams(query).has(ENGINE_PARAM) }
}

interface Glue {
  imports: string[]
  body: string[]
  /** Each name the glue exports, with the local binding it exports and whether it is a function
   * the glue declares. */
  exports: { name: string; local: string; free: boolean }[]
}

/** Splits wasm-bindgen's ES module glue into its imports, its body without `export`, and what it
 * exported. Throws on a shape the factory cannot wrap, as when an upgrade changes the glue. */
function split(source: string): Glue {
  const glue: Glue = { imports: [], body: [], exports: [] }
  for (const line of source.split("\n")) {
    const declared = EXPORTED_DECLARATION.exec(line)
    const listed = EXPORT_LIST.exec(line)
    if (IMPORT_LINE.test(line)) {
      glue.imports.push(line)
    } else if (declared) {
      glue.exports.push({ name: declared[2], local: declared[2], free: declared[1] === FUNCTION })
      glue.body.push(line.slice("export ".length))
    } else if (listed) {
      for (const entry of listed[1].split(",").map((entry) => entry.trim()).filter(Boolean)) {
        const parsed = EXPORT_ENTRY.exec(entry)
        if (!parsed) throw new Error(`The engine's glue exports \`${entry}\`, which the engine factory cannot wrap`)
        glue.exports.push({ name: parsed[2] ?? parsed[1], local: parsed[1], free: false })
      }
    } else if (line.startsWith("export")) {
      throw new Error(`The engine's glue has an export the engine factory cannot wrap: ${line}`)
    } else {
      glue.body.push(line)
    }
  }
  if (!glue.exports.some(({ name }) => name === "default")) throw new Error("The engine's glue no longer exports its init as default")
  return glue
}

/** The glue as a module exporting `engine()`, which runs the whole glue again on each call and
 * answers what it would have exported, its init as `default`. Each engine calls its wasm instance
 * through `guardedExports`, so once a call faults, even the glue's own cleanup after it never
 * reaches the instance. */
export function engineFactory(source: string): string {
  const { imports, body, exports } = split(source)
  if (body.filter((line) => line.includes(INSTANCE_EXPORTS)).length !== 1) throw new Error(`The engine's glue no longer takes its instance's exports as \`${INSTANCE_EXPORTS}\``)
  const guarded = body.map((line) => line.replace(INSTANCE_EXPORTS, "wasm = guardedExports(instance.exports);"))
  const answer = exports.map(({ name, local }) => (name === local ? name : `${name}: ${local}`)).join(", ")
  return [...imports, `import { guardedExports } from ${JSON.stringify(FAULTS_MODULE)};`, "export function engine() {", ...guarded, `return { ${answer} };`, "}", ""].join("\n")
}

/** The glue as the shared engine on engines from `factory`, the module `engineFactory` made of it,
 * exporting what the glue exports: its init, each free function run by `sharedEngine`, which
 * replaces an instance one faults, and the rest from the first engine. */
export function sharedModule(source: string, factory: string): string {
  const { exports } = split(source)
  const lines = [`import { engine } from ${JSON.stringify(factory)};`, `import { sharedEngine } from ${JSON.stringify(FAULTS_MODULE)};`, "const shared = sharedEngine.serve(engine);"]
  for (const { name, free } of exports) {
    const value = name === "default" ? "shared.init" : free ? `shared.free(${JSON.stringify(name)})` : `shared.first.${name}`
    lines.push(name === "default" ? `export default ${value};` : `export const ${name} = ${value};`)
  }
  return [...lines, ""].join("\n")
}
