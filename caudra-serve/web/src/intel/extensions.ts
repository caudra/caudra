import { Compartment, EditorState } from "@codemirror/state"
import { lintGutter, setDiagnostics } from "@codemirror/lint"
import type { EditorView } from "@codemirror/view"
import { pathDiagnostics, type IntelHostState } from "@/store/intel"
import { completion, completionSlot } from "@/workbench/editing"
import { intelCompletion } from "./completion"
import { intelHover } from "./hover"
import { navigation } from "./navigation"
import { visibleRange } from "./positions"
import type { IntelRuntime } from "./runtime"
import type { IntelPreferences } from "./settings"
import type { Symbol } from "./schema"

export type IntelBinding = { runtime?: IntelRuntime; state?: IntelHostState; preferences: IntelPreferences; revision: number; open: (target: Symbol) => void }
export const intelSlot = new Compartment()

export function configureIntel(view: EditorView, path: string, binding?: IntelBinding) {
  const runtime = binding?.runtime
  const ready = runtime && binding.preferences.enabled && binding.state?.phase === "connected"
  const capabilities = ready ? binding.state?.capabilities : undefined
  const extensions = [
    capabilities?.diagnostics ? [lintGutter(), EditorState.transactionExtender.of(transaction => transaction.docChanged ? setDiagnostics(transaction.state, []) : null)] : [],
    capabilities?.hover ? intelHover(runtime!, path) : [],
    capabilities?.definition ? navigation(runtime!, path, target => binding!.open(target)) : [],
  ]
  view.dispatch({ effects: [intelSlot.reconfigure(extensions), completionSlot.reconfigure(completion(Boolean(ready && binding.preferences.automaticCompletion && binding.state?.status?.state === "ready" && capabilities?.completion), capabilities?.completion ? intelCompletion(runtime!, path) : undefined))] })
}

export function updateDiagnostics(view: EditorView, path: string, binding?: IntelBinding) {
  const report = pathDiagnostics(binding?.state, path)
  const items = binding?.preferences.enabled && binding.state?.phase === "connected" && binding.runtime?.matches(path, view.state.sliceDoc()) && (report?.scope !== "overlay" || report.revision === binding.revision) ? report?.items ?? [] : []
  view.dispatch(setDiagnostics(view.state, items.map(item => ({ ...visibleRange(view.state.doc, item.range), severity: item.severity === "information" ? "info" : item.severity, message: item.message, source: "Syntax" }))))
}
