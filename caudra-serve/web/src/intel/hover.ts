import { Prec, StateEffect, StateField } from "@codemirror/state"
import { closeCompletion } from "@codemirror/autocomplete"
import { EditorView, hoverTooltip, keymap, showTooltip, ViewPlugin, type Tooltip } from "@codemirror/view"
import { exactnessLabel } from "./completion"
import { references } from "./navigation"
import { offsetAt, positionAt } from "./positions"
import type { IntelRuntime } from "./runtime"
import { copyText } from "#web/lib/clipboard"
import type { Position } from "@/intel/schema"

export function intelHover(runtime: IntelRuntime, path: string, peek?: (position: Position) => void) {
  const lifetime = new AbortController()
  const load = async (view: EditorView, pos: number): Promise<Tooltip | null> => {
    const doc = view.state.doc
    if (!runtime.matches(path, view.state.sliceDoc())) return null
    const reply = await runtime.query("hover", { path, ...positionAt(doc, pos) }, { signal: lifetime.signal })
    if (view.state.doc !== doc || reply?.kind !== "hover" || !reply.result) return null
    const hover = reply.result
    if (!hover.symbols.length && !hover.diagnostics.length) return null
    return { pos: hover.range ? offsetAt(doc, hover.range.start) : pos, end: hover.range ? offsetAt(doc, hover.range.end) : pos, above: true, create: () => {
      const dom = document.createElement("div")
      dom.className = "cm-intel-tooltip"
      const text = (tag: string, value: string) => { const node = document.createElement(tag); node.textContent = value; dom.append(node) }
      for (const symbol of hover.symbols) {
        text("pre", symbol.signature ?? symbol.name)
        text("p", [symbol.kind, exactnessLabel(symbol.exactness)].filter(Boolean).join(" · "))
        if (symbol.documentation) text("p", symbol.documentation)
      }
      for (const diagnostic of hover.diagnostics) {
        text("p", `Syntax · ${diagnostic.severity}: ${diagnostic.message}`)
        const button = document.createElement("button")
        button.className = "wb-action"
        button.textContent = "Copy diagnostic"
        button.onclick = () => { void copyText(diagnostic.message).then(() => { button.textContent = "Copied" }, () => { button.textContent = "Copy failed" }) }
        dom.append(button)
      }
      const cancel = new AbortController()
      if (hover.symbols.length && runtime.state.capabilities?.references) {
        const button = document.createElement("button")
        button.className = "wb-action"
        button.textContent = "Count references"
        button.onclick = () => {
          button.disabled = true
          void references(runtime, path, positionAt(doc, pos), cancel.signal).then(result => {
            if (cancel.signal.aborted) return
            button.textContent = result?.kind === "references" ? `~${result.result.length}${result.truncated ? "+" : ""} references (approximate)` : "References unavailable"
            if (result?.kind === "references" && peek) {
              button.disabled = false
              button.onclick = () => peek(positionAt(doc, pos))
            }
          })
        }
        dom.append(button)
      }
      return { dom, destroy: () => cancel.abort() }
    } }
  }
  const show = StateEffect.define<Tooltip | null>()
  const keyboard = StateField.define<Tooltip | null>({
    create: () => null,
    update(value, transaction) {
      if (transaction.docChanged || transaction.selection) return null
      for (const effect of transaction.effects) if (effect.is(show)) value = effect.value
      return value
    },
    provide: field => showTooltip.from(field),
  })
  return [hoverTooltip(load, { hideOnChange: true }), keyboard, ViewPlugin.define(() => ({ destroy: () => lifetime.abort() })),
    Prec.high(keymap.of([
      { key: "Mod-k Mod-i", run: view => { closeCompletion(view); const state = view.state; void load(view, state.selection.main.head).then(tooltip => { if (!lifetime.signal.aborted && view.state.doc === state.doc && view.state.selection.eq(state.selection)) view.dispatch({ effects: show.of(tooltip) }) }); return true } },
      { key: "Escape", run: view => { if (!view.state.field(keyboard)) return false; view.dispatch({ effects: show.of(null) }); return true } },
    ])),
    EditorView.theme({ ".cm-intel-tooltip": { padding: "8px", maxWidth: "min(480px, 90vw)", maxHeight: "320px", overflow: "auto" }, ".cm-intel-tooltip pre, .cm-intel-tooltip p": { whiteSpace: "pre-wrap", overflowWrap: "anywhere", margin: "0 0 4px" } }),
  ]
}
