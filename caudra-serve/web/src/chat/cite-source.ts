import type { Context } from "@/composer/draft"
import { MESSAGE_LIST, selectionMarkdown } from "#web/chat/selection-markdown"

export const CITE_LABEL = "Cite in composer"
export const CITE_KEYS = "mod+shift+l"
export const CITE_REPLY = "Reply"
export const CITE_PROMPT = "Your message"
export const CITE_THINKING = "Thinking"
export const CITE_CONVERSATION = "Conversation"
export const NOTHING_TO_CITE = "Select text in the conversation or an open file first."
export const CITED_OUT_OF_VIEW = "Quoted in the composer."
const CITE_SOURCE = "[data-cite]"
const editors = new WeakMap<Element, () => EditorSelection | null>()

export interface EditorSelection {
  text: string
  from: number
  to: number
}

export function toolCiteLabel(tool: string | null | undefined): string {
  return `${tool ?? "Tool"} output`
}

export function watchEditorSelection(
  host: Element,
  read: () => EditorSelection | null
): () => void {
  editors.set(host, read)
  return () => editors.delete(host)
}

function editorContext(path: string, picked: EditorSelection | null): Context | null {
  if (!picked?.text.trim()) return null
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

function holds(source: HTMLElement, range: Range): boolean {
  if (source.contains(range.endContainer)) return true
  const inside = range.cloneRange()
  inside.setEnd(source, source.childNodes.length)
  return inside.toString().trim() === range.toString().trim()
}

export function citedRange(): { range: Range; context: Context } | null {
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
  if (!source || !label) return null
  const read = editors.get(source)
  const context = read ? editorContext(label, read()) : selectionContext(label, source, range, selection)
  return context && { range, context }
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
