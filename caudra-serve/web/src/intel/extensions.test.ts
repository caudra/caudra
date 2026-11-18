import { afterEach, expect, spyOn, test } from "bun:test"
import { EditorState } from "@codemirror/state"
import { EditorView } from "@codemirror/view"
import { diagnosticCount } from "@codemirror/lint"
import { completionStatus, startCompletion } from "@codemirror/autocomplete"
import { editing } from "#web/workbench/editing"
import { emptyIntelHost } from "@/store/intel"
import { configureIntel, intelSlot, updateDiagnostics, type IntelBinding } from "./extensions"
import { IntelRuntime } from "./runtime"
import { intelHover } from "./hover"

const PATH = "main.rs"
const TEXT = "fn main() { let x = 1 }"
const views: EditorView[] = []
afterEach(() => { for (const view of views.splice(0)) view.destroy(); document.body.replaceChildren() })

test("keyboard hover closes on Escape", async () => {
  const runtime = new IntelRuntime({ fileInfo: async () => ({ supported: true, indexed: true }), status: async () => ({ enabled: false, state: "disabled" }), connect: () => new Promise(() => undefined), query: () => new Promise(() => undefined) }, () => undefined)
  spyOn(runtime, "matches").mockReturnValue(true)
  spyOn(runtime, "query").mockResolvedValue({ kind: "hover", indexGeneration: 1, exactness: "exact", provider: "graph", coverage: { indexed: 1, skipped: 0, truncated: 0 }, stale: false, truncated: false, result: { diagnostics: [], symbols: [{ name: "main", kind: "function", path: PATH, range: { start: { line: 0, character: 3 }, end: { line: 0, character: 7 } }, exactness: "exact", provider: "graph" }] } })
  const view = new EditorView({ parent: document.body, state: EditorState.create({ doc: TEXT, extensions: [editing({ path: PATH }), intelHover(runtime, PATH)] }) })
  views.push(view)
  view.focus()
  startCompletion(view)
  expect(completionStatus(view.state)).not.toBeNull()
  const press = (key: string, ctrlKey = false) => view.contentDOM.dispatchEvent(new KeyboardEvent("keydown", { key, ctrlKey, bubbles: true, cancelable: true }))
  press("k", true)
  press("i", true)
  expect(completionStatus(view.state)).toBeNull()
  await Promise.resolve()
  await Promise.resolve()
  expect(view.dom.querySelector(".cm-intel-tooltip")).not.toBeNull()
  press("Escape")
  expect(view.dom.querySelector(".cm-intel-tooltip")).toBeNull()
})

test("pushed syntax diagnostics clear in the same transaction as an edit", () => {
  const runtime = new IntelRuntime({ fileInfo: async () => ({ supported: true, indexed: true }), status: async () => ({ enabled: false, state: "disabled" }), connect: () => new Promise(() => undefined), query: () => new Promise(() => undefined) }, () => undefined)
  runtime.syncDocuments({ [PATH]: { path: PATH, draft: TEXT, revision: 1, snapshot: { kind: "text", contents: TEXT, hash: "h" }, saving: false, issue: null, error: null } })
  const view = new EditorView({ parent: document.body, state: EditorState.create({ doc: TEXT, extensions: [EditorView.cspNonce.of("test-nonce"), editing({ path: PATH }), intelSlot.of([])] }) })
  views.push(view)
  const binding: IntelBinding = {
    runtime, revision: 1, open: () => undefined, preferences: { enabled: true, automaticCompletion: true },
    state: { ...emptyIntelHost(), phase: "connected", overlays: { [PATH]: 1 }, capabilities: { diagnostics: true, definition: false, references: false, hover: false, completion: false, documentSymbols: false, workspaceSymbols: false, highlights: false, callHierarchy: false }, diagnostics: {
      [PATH]: { overlay: { path: PATH, scope: "overlay", revision: 1, truncated: false, items: [{ message: "missing ;", code: "missing", source: "syntax", severity: "error", exactness: "exact", provider: "graph", range: { start: { line: 0, character: 20 }, end: { line: 0, character: 20 } } }] } },
    } },
  }
  configureIntel(view, PATH, binding)
  updateDiagnostics(view, PATH, binding)
  expect(diagnosticCount(view.state)).toBe(1)
  expect(view.dom.querySelector(".cm-lintRange-error")).not.toBeNull()
  view.dispatch({ changes: { from: 20, insert: ";" } })
  expect(diagnosticCount(view.state)).toBe(0)
  updateDiagnostics(view, PATH, binding)
  expect(diagnosticCount(view.state)).toBe(0)
})
