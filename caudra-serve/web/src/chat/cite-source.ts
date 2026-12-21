import type { Context } from "@/composer/draft"
import { copiesText, MESSAGE_LIST, selectionMarkdown } from "#web/chat/selection-markdown"

export const CITE_KEYS = "mod+shift+l"
export const CITE_THINKING = "Thinking"
export const CITE_CONVERSATION = "Conversation"
export const NOTHING_TO_CITE = "Select text in the conversation or an open file first."
const CITE_SOURCE = "[data-cite]"
/** Marks a conversation whose text must not be quoted into a saved session's draft. */
export const UNCITED = "data-uncited"
const editors = new WeakMap<Element, CitedEditor>()
const destinations = new WeakMap<Element, CiteDestination>()

/** Adds a cited context where its source chose, and says whether it took it. */
export type CiteDestination = (context: Context) => boolean

export interface Cited {
  range: Range
  context: Context
  /** Where the source inside an element `citeInto` named sends it, in place of the open session's composer. */
  destination: CiteDestination | null
}

export interface EditorSelection {
  text: string
  from: number
  to: number
}

/** The context an editor's selection cites, or null to cite it as lines of the file its source names. */
export type EditorCite = (picked: EditorSelection) => Context | null

interface CitedEditor {
  read: () => EditorSelection | null
  cite?: EditorCite
}

export function toolCiteLabel(tool: string | null | undefined): string {
  return `${tool ?? "Tool"} output`
}

export function watchEditorSelection(
  host: Element,
  read: () => EditorSelection | null,
  cite?: EditorCite
): () => void {
  editors.set(host, { read, cite })
  return () => editors.delete(host)
}

/** Sends what the sources inside `within` cite to `destination`, by the cite shortcut and the offer over a selection,
 * until the returned function runs. A chat's own offer leaves those sources alone. */
export function citeInto(within: Element, destination: CiteDestination): () => void {
  destinations.set(within, destination)
  return () => destinations.delete(within)
}

function destinationOf(source: Element): CiteDestination | null {
  for (let node: Element | null = source; node; node = node.parentElement) {
    const destination = destinations.get(node)
    if (destination) return destination
  }
  return null
}

function editorContext(path: string, { read, cite }: CitedEditor): Context | null {
  const picked = read()
  if (!picked?.text.trim()) return null
  const cited = cite?.(picked)
  if (cited) return cited
  const lines = picked.from === picked.to ? `${picked.from}` : `${picked.from}-${picked.to}`
  return {
    label: `${path}:${lines}`,
    text: picked.text,
    source: { kind: "file", uri: path, line: picked.from }
  }
}

function sourceOf(node: Node): HTMLElement | null {
  return (
    (node instanceof Element ? node : node.parentElement)?.closest<HTMLElement>(CITE_SOURCE) ?? null
  )
}

/** Whether `range` cites only `source`: past its end it covers no text a copy
 * keeps, such as the turn's time a triple-click on a reply's last paragraph
 * reaches once the turn ends. */
function holds(source: HTMLElement, range: Range): boolean {
  if (source.contains(range.endContainer)) return true
  const past = range.cloneRange()
  past.setStart(source, source.childNodes.length)
  return !copiesText(past)
}

export function citedRange(): Cited | null {
  const selection = document.getSelection()
  if (
    !selection?.rangeCount ||
    selection.isCollapsed ||
    document.activeElement?.matches("input, textarea")
  )
    return null
  const range = selection.getRangeAt(0)
  const start = sourceOf(range.startContainer)
  const source = start && holds(start, range) ? start : sourceOf(range.commonAncestorContainer)
  const label = source?.dataset.cite
  if (!source || !label || source.closest(`[${UNCITED}]`)) return null
  const editor = editors.get(source)
  const context = editor ? editorContext(label, editor) : selectionContext(label, source, range, selection)
  return context && { range, context, destination: destinationOf(source) }
}

/** What the editor inside `within` has selected, as `citedRange` would cite it, wherever the page's selection is. */
export function editorSelectionContext(within: Element): Context | null {
  const source = within.querySelector<HTMLElement>(CITE_SOURCE)
  const editor = source && editors.get(source)
  return editor && source.dataset.cite ? editorContext(source.dataset.cite, editor) : null
}

/** The selection in a cited source as text, or as Markdown in the conversation. */
function selectionContext(label: string, source: HTMLElement, range: Range, selection: Selection): Context | null {
  const list = source.closest(`[${MESSAGE_LIST}]`)
  const text = (list && selectionMarkdown(range, list)) || selection.toString().trim()
  return text ? { label, text, source: { kind: "selection" } } : null
}

export function selectedContext(): Context | null {
  return citedRange()?.context ?? null
}
