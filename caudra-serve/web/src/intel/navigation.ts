import { StateEffect, StateField } from "@codemirror/state"
import { Decoration, EditorView, keymap, showTooltip, ViewPlugin, type DecorationSet, type Tooltip } from "@codemirror/view"
import { exactnessLabel } from "./completion"
import { positionAt } from "./positions"
import type { IntelRuntime } from "./runtime"
import type { Position, Symbol } from "@/intel/schema"

export function references(runtime: IntelRuntime, path: string, position: Position, signal?: AbortSignal) {
  return runtime.query("references", { path, ...position, includeDeclaration: false }, { signal })
}

export function navigation(runtime: IntelRuntime, path: string, open: (target: Symbol) => void) {
  const mark = StateEffect.define<{ from: number; to: number } | null>()
  const link = StateField.define<DecorationSet>({
    create: () => Decoration.none,
    update(value, transaction) {
      if (transaction.docChanged) return Decoration.none
      for (const effect of transaction.effects) if (effect.is(mark)) value = effect.value ? Decoration.set([Decoration.mark({ class: "cm-intel-link" }).range(effect.value.from, effect.value.to)]) : Decoration.none
      return value
    },
    provide: field => EditorView.decorations.from(field),
  })
  const choose = StateEffect.define<Tooltip | null>()
  const chooser = StateField.define<Tooltip | null>({
    create: () => null,
    update(value, transaction) {
      if (transaction.docChanged || transaction.selection) return null
      for (const effect of transaction.effects) if (effect.is(choose)) value = effect.value
      return value
    },
    provide: field => showTooltip.from(field),
  })
  let request = 0
  const cancel = new AbortController()
  const jump = async (view: EditorView, pos: number) => {
    if (!runtime.matches(path, view.state.sliceDoc())) return
    const id = ++request
    const doc = view.state.doc
    const reply = await runtime.query("definition", { path, ...positionAt(doc, pos) }, { signal: cancel.signal })
    if (id !== request || view.state.doc !== doc || reply?.kind !== "definition" || reply.result.length === 0) return
    if (reply.result.length === 1) { open(reply.result[0]); return }
    view.dispatch({ effects: choose.of({ pos, above: false, create: () => {
      const dom = document.createElement("div")
      dom.className = "cm-intel-tooltip"
      dom.setAttribute("role", "dialog")
      dom.setAttribute("aria-label", "Choose definition")
      for (const target of reply.result) {
        const button = document.createElement("button")
        button.className = "wb-action block"
        button.textContent = `${target.name} · ${target.path}:${target.selectionRange.start.line + 1} · ${exactnessLabel(target.exactness) || "Exact"}`
        button.onclick = () => { view.dispatch({ effects: choose.of(null) }); open(target) }
        dom.append(button)
      }
      dom.onkeydown = event => { if (event.key === "Escape") { view.dispatch({ effects: choose.of(null) }); view.focus() } }
      return { dom, mount: () => dom.querySelector("button")?.focus() }
    } }) })
  }
  return [link, chooser, ViewPlugin.define(() => ({ destroy: () => { request++; cancel.abort() } })), EditorView.theme({ ".cm-intel-link": { textDecoration: "underline", cursor: "pointer" } }),
    EditorView.domEventHandlers({
      mousemove(event, view) {
        const pos = event.ctrlKey || event.metaKey ? view.posAtCoords({ x: event.clientX, y: event.clientY }) : null
        const word = pos === null ? null : view.state.wordAt(pos)
        view.dispatch({ effects: mark.of(word ? { from: word.from, to: word.to } : null) })
      },
      mouseleave(_event, view) { view.dispatch({ effects: mark.of(null) }) },
      keyup(event, view) { if (!event.ctrlKey && !event.metaKey) view.dispatch({ effects: mark.of(null) }) },
      mousedown(event, view) {
        if (event.button !== 0 || !(event.ctrlKey || event.metaKey)) return false
        const pos = view.posAtCoords({ x: event.clientX, y: event.clientY })
        if (pos === null) return false
        event.preventDefault()
        void jump(view, pos)
        return true
      },
    }),
    keymap.of([{ key: "F12", run: view => { void jump(view, view.state.selection.main.head); return true } }, { key: "Escape", run: view => { if (!view.state.field(chooser)) return false; view.dispatch({ effects: choose.of(null) }); return true } }]),
    EditorView.updateListener.of(update => { if (update.docChanged) request++ }),
  ]
}
