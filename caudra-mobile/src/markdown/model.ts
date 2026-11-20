import type { BlockContent, DefinitionContent, FootnoteDefinition, Nodes, PhrasingContent, RootContent, TableRow } from "mdast"
import { fromMarkdown } from "mdast-util-from-markdown"
import { gfmFromMarkdown } from "mdast-util-gfm"
import { gfm } from "micromark-extension-gfm"

import { linkable } from "@/chat/markdown-blocks"

export type Emphasis = "strong" | "emphasis" | "delete"

export type Inline =
  | { type: "text"; text: string }
  | { type: "code"; text: string }
  | { type: "styled"; style: Emphasis; children: Inline[] }
  | { type: "link"; href: string | null; children: Inline[] }
  | { type: "file"; path: string; line?: number; children: Inline[] }
  | { type: "image"; src: string; alt: string }
  | { type: "footnote"; number: number }
  | { type: "break" }

export interface ListItem {
  /** Whether a task item is done, or null where the item is no task. */
  checked: boolean | null
  children: Block[]
}

export type Block =
  | { type: "paragraph"; children: Inline[] }
  | { type: "heading"; depth: number; children: Inline[] }
  | { type: "code"; language: string | null; text: string }
  | { type: "list"; ordered: boolean; start: number; items: ListItem[] }
  | { type: "quote"; children: Block[] }
  | { type: "table"; header: Inline[][]; rows: Inline[][][] }
  | { type: "rule" }
  | { type: "definition"; number: number; children: Block[] }

const FIRST_ITEM = 1
const STYLES: Partial<Record<PhrasingContent["type"], Emphasis>> = { strong: "strong", emphasis: "emphasis", delete: "delete" }

/** Link reference definitions by identifier: the first of each wins, as CommonMark says. */
type Definitions = { links: Map<string, string>; notes: Map<string, FootnoteDefinition>; numbers: Map<string, number> }

function definitionsOf(node: Nodes, found: Definitions = { links: new Map(), notes: new Map(), numbers: new Map() }): Definitions {
  if (node.type === "definition" && !found.links.has(node.identifier)) found.links.set(node.identifier, node.url)
  if (node.type === "footnoteDefinition" && !found.notes.has(node.identifier)) found.notes.set(node.identifier, node)
  if ("children" in node) for (const child of node.children) definitionsOf(child, found)
  return found
}

function link(url: string, children: Inline[]): Inline {
  const href = linkable(url)
  const local = url.replace(/^file:\/\/(?=\/[^/])/i, "")
  if (!href && local && !/^(?:[a-z][a-z\d+.-]*:|\/\/|[?#])/i.test(local)) {
    try {
      const path = decodeURIComponent(local.split(/[?#]/)[0]!)
      const line = Number(/#L([1-9]\d*)(?:-L\d+)?$/.exec(local)?.[1])
      if (path && !/[\x00-\x1f\\]/.test(path)) return { type: "file", path, ...(Number.isSafeInteger(line) && { line }), children }
    } catch { /* Malformed escapes leave only the label. */ }
  }
  return { type: "link", href, children }
}

function inlines(nodes: readonly PhrasingContent[], definitions: Definitions): Inline[] {
  return nodes.flatMap((node) => inline(node, definitions))
}

function inline(node: PhrasingContent, definitions: Definitions): Inline[] {
  switch (node.type) {
    case "text":
    case "html":
      return [{ type: "text", text: node.value }]
    case "inlineCode":
      return [{ type: "code", text: node.value }]
    case "strong":
    case "emphasis":
    case "delete":
      return [{ type: "styled", style: STYLES[node.type]!, children: inlines(node.children, definitions) }]
    case "link":
    case "linkReference":
      return [link(node.type === "link" ? node.url : definitions.links.get(node.identifier) ?? "", inlines(node.children, definitions))]
    case "image":
    case "imageReference":
      return [{ type: "image", src: node.type === "image" ? node.url : definitions.links.get(node.identifier) ?? "", alt: node.alt ?? "" }]
    case "break":
      return [{ type: "break" }]
    case "footnoteReference": {
      const number = definitions.numbers.get(node.identifier) ?? definitions.numbers.size + 1
      definitions.numbers.set(node.identifier, number)
      return [{ type: "footnote", number }]
    }
    default:
      return []
  }
}

function rowCells(row: TableRow, definitions: Definitions): Inline[][] {
  return row.children.map((cell) => inlines(cell.children, definitions))
}

function blocks(nodes: readonly (RootContent | BlockContent | DefinitionContent)[], definitions: Definitions): Block[] {
  return nodes.flatMap((node) => block(node, definitions))
}

function block(node: RootContent | BlockContent | DefinitionContent, definitions: Definitions): Block[] {
  switch (node.type) {
    case "paragraph":
      return [{ type: "paragraph", children: inlines(node.children, definitions) }]
    case "heading":
      return [{ type: "heading", depth: node.depth, children: inlines(node.children, definitions) }]
    case "code":
      return [{ type: "code", language: node.lang ?? null, text: node.value }]
    case "html":
      return [{ type: "paragraph", children: [{ type: "text", text: node.value }] }]
    case "blockquote":
      return [{ type: "quote", children: blocks(node.children, definitions) }]
    case "list":
      return [
        {
          type: "list",
          ordered: node.ordered === true,
          start: node.start ?? FIRST_ITEM,
          items: node.children.map((item) => ({ checked: item.checked ?? null, children: blocks(item.children, definitions) })),
        },
      ]
    case "table": {
      const [head, ...rows] = node.children
      return [{ type: "table", header: head === undefined ? [] : rowCells(head, definitions), rows: rows.map((row) => rowCells(row, definitions)) }]
    }
    case "thematicBreak":
      return [{ type: "rule" }]
    default:
      return []
  }
}

/** `text` as GitHub-flavoured Markdown, in blocks the native renderer draws. */
export function parseMarkdown(text: string): Block[] {
  const root = fromMarkdown(text, { extensions: [gfm()], mdastExtensions: [gfmFromMarkdown()] })
  const definitions = definitionsOf(root)
  const result = blocks(root.children, definitions)
  for (const [id, number] of definitions.numbers) {
    const note = definitions.notes.get(id)
    if (note) result.push({ type: "definition", number, children: blocks(note.children, definitions) })
  }
  return result
}
