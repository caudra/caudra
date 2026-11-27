import { engine } from "@ironcalc/wasm/wasm.js?engine"
import wasmUrl from "@ironcalc/wasm/wasm_bg.wasm?url"
import { init } from "@ironcalc/workbook"

export { engine }

const LOAD_FAILED = "The spreadsheet engine did not load"

/** Fetches and compiles IronCalc's wasm, which each view's engine starts from, and starts with it
 * the shared engine IronCalc's workbook calls its free functions on. */
export async function compileEngine(): Promise<WebAssembly.Module> {
  const response = await fetch(wasmUrl)
  if (!response.ok) throw new Error(`${LOAD_FAILED} (HTTP ${response.status})`)
  const module = await WebAssembly.compile(await response.arrayBuffer())
  await init({ module_or_path: module })
  return module
}
