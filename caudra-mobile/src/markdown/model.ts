import type { BlockContent, DefinitionContent, Nodes, PhrasingContent, RootContent, TableRow } from "mdast"
import { fromMarkdown } from "mdast-util-from-markdown"
import { gfmFromMarkdown } from "mdast-util-gfm"
import { gfm } from "micromark-extension-gfm"

import { linkable } from "@/chat/markdown-blocks"

export type Emphasis = "strong" | "emphasis" | "delete"

/** Text inside a block, as the native renderer draws it. A link that is no
 * http(s) or mailto address keeps its text with a null target. */
export type Inline =
  | { type: "text"; text: string }
  | { type: "code"; text: string }
  | { type: "styled"; style: Emphasis; children: Inline[] }
  | { type: "link"; href: string | null; children: Inline[] }
  | { type: "break" }

export interface ListItem {
  /** Whether a task item is done, or null where the item is no task. */
  checked: boolean | null
  children: Block[]
}

/** A block of agent Markdown, reduced to what a phone draws. Raw HTML shows as
 * text, an image as a link to it, and a table cell holds inline text only. */
export type Block =
  | { type: "paragraph"; children: Inline[] }
  | { type: "heading"; depth: number; children: Inline[] }
  | { type: "code"; language: string | null; text: string }
  | { type: "list"; ordered: boolean; start: number; items: ListItem[] }
  | { type: "quote"; children: Block[] }
  | { type: "table"; header: Inline[][]; rows: Inline[][][] }
  | { type: "rule" }

const IMAGE_LABEL = "Image"
const FIRST_ITEM = 1
const STYLES: Partial<Record<PhrasingContent["type"], Emphasis>> = { strong: "strong", emphasis: "emphasis", delete: "delete" }

/** Link reference definitions by identifier: the first of each wins, as CommonMark says. */
type Definitions = ReadonlyMap<string, string>

function definitionsOf(node: Nodes, found = new Map<string, string>()): Definitions {
  if (node.type === "definition" && !found.has(node.identifier)) found.set(node.identifier, node.url)
  if ("children" in node) for (const child of node.children) definitionsOf(child, found)
  return found
}

function referenced(definitions: Definitions, identifier: string): string | null {
  const url = definitions.get(identifier)
  return url === undefined ? null : linkable(url)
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
      return [{ type: "link", href: linkable(node.url), children: inlines(node.children, definitions) }]
    case "linkReference":
      return [{ type: "link", href: referenced(definitions, node.identifier), children: inlines(node.children, definitions) }]
    case "image":
      return [{ type: "link", href: linkable(node.url), children: [{ type: "text", text: node.alt || IMAGE_LABEL }] }]
    case "imageReference":
      return [{ type: "link", href: referenced(definitions, node.identifier), children: [{ type: "text", text: node.alt || IMAGE_LABEL }] }]
    case "break":
      return [{ type: "break" }]
    case "footnoteReference":
      return [{ type: "text", text: `[${node.label ?? node.identifier}]` }]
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
    case "footnoteDefinition":
      return [{ type: "quote", children: [{ type: "paragraph", children: [{ type: "text", text: `[${node.label ?? node.identifier}]` }] }, ...blocks(node.children, definitions)] }]
    default:
      return []
  }
}

/** `text` as GitHub-flavoured Markdown, in blocks the native renderer draws. */
export function parseMarkdown(text: string): Block[] {
  const root = fromMarkdown(text, { extensions: [gfm()], mdastExtensions: [gfmFromMarkdown()] })
  return blocks(root.children, definitionsOf(root))
}
