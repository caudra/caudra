import { Compartment, EditorState } from "@codemirror/state"
import { lintGutter, setDiagnostics } from "@codemirror/lint"
import { keymap, type EditorView } from "@codemirror/view"
import { pathDiagnostics, type IntelHostState } from "@/store/intel"
import { completion, completionSlot } from "#web/workbench/editing"
import { intelCompletion } from "./completion"
import { intelHover } from "./hover"
import { navigation } from "./navigation"
import { positionAt, visibleRange } from "./positions"
import type { IntelRuntime } from "./runtime"
import type { IntelPreferences } from "@/intel/settings"
import type { Position, Symbol } from "@/intel/schema"

export type IntelBinding = { runtime?: IntelRuntime; state?: IntelHostState; preferences: IntelPreferences; revision: number; open: (target: Symbol) => void; references?: (position: Position) => void; problem?: (position: Position, direction: 1 | -1) => void; cursor?: (position: Position) => void }
export const intelSlot = new Compartment()

export function configureIntel(view: EditorView, path: string, binding?: IntelBinding) {
  const runtime = binding?.runtime
  const ready = runtime && binding.preferences.enabled && binding.state?.phase === "connected"
  const capabilities = ready ? binding.state?.capabilities : undefined
  const extensions = [
    capabilities?.diagnostics ? [lintGutter(), EditorState.transactionExtender.of(transaction => transaction.docChanged ? setDiagnostics(transaction.state, []) : null)] : [],
    capabilities?.hover ? intelHover(runtime!, path, binding?.references) : [],
    capabilities?.definition ? navigation(runtime!, path, target => binding!.open(target)) : [],
    keymap.of([
      { key: "Shift-F12", run: view => { if (!capabilities?.references || !binding?.references) return false; binding.references(positionAt(view.state.doc, view.state.selection.main.head)); return true } },
      ...([1, -1] as const).map(direction => ({ key: direction === 1 ? "F8" : "Shift-F8", run: (view: EditorView) => { if (!ready || !binding?.problem) return false; binding.problem(positionAt(view.state.doc, view.state.selection.main.head), direction); return true } })),
    ]),
  ]
  view.dispatch({ effects: [intelSlot.reconfigure(extensions), completionSlot.reconfigure(completion(Boolean(ready && binding.preferences.automaticCompletion && binding.state?.status?.state === "ready" && capabilities?.completion), capabilities?.completion ? intelCompletion(runtime!, path) : undefined))] })
}

export function updateDiagnostics(view: EditorView, path: string, binding?: IntelBinding) {
  const report = pathDiagnostics(binding?.state, path)
  const items = binding?.preferences.enabled && binding.state?.phase === "connected" && binding.runtime?.matches(path, view.state.sliceDoc()) && (report?.scope !== "overlay" || report.revision === binding.revision) ? report?.items ?? [] : []
  view.dispatch(setDiagnostics(view.state, items.map(item => ({ ...visibleRange(view.state.doc, item.range), severity: item.severity === "information" ? "info" : item.severity, message: item.message, source: "Syntax" }))))
}
