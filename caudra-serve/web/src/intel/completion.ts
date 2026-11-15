import type { CompletionSource } from "@codemirror/autocomplete"
import { offsetAt, positionAt } from "./positions"
import type { IntelRuntime } from "./runtime"

export const exactnessLabel = (value: "exact" | "approximate" | "nameOnly") => value === "exact" ? "" : value === "approximate" ? "Approximate" : "Name-only"

export function intelCompletion(runtime: IntelRuntime, path: string): CompletionSource {
  return async context => {
    if (!runtime.matches(path, context.state.sliceDoc())) return null
    const cancel = new AbortController()
    context.addEventListener("abort", () => cancel.abort(), { onDocChange: true })
    const reply = await runtime.query("completion", { path, ...positionAt(context.state.doc, context.pos), limit: 100 }, { signal: cancel.signal })
    if (context.aborted || reply?.kind !== "completion") return null
    return {
      from: offsetAt(context.state.doc, reply.result.range.start),
      to: offsetAt(context.state.doc, reply.result.range.end),
      options: reply.result.items.map(item => ({ label: item.label, type: item.kind, detail: [item.detail, exactnessLabel(item.exactness)].filter(Boolean).join(" · "), boost: item.source === "sameFile" ? 2 : item.source === "mentioned" ? 1 : 0 })),
    }
  }
}
