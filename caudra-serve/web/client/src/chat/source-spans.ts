import type { Properties, Root, RootContent } from "hast"

export const SOURCE_START = "data-source-start"
export const SOURCE_END = "data-source-end"
export const SOURCE_ATOMIC = "data-source-atomic"
export const SOURCE_TABLE = "data-source-table"
/** Elements a copy takes whole, since part of one is not Markdown that draws the same. */
const ATOMIC_TAGS = new Set(["a", "img", "input", "pre", "sup"])
const MATH_CLASSES = new Set(["math-inline", "math-display"])

function atomic(tagName: string, properties: Properties): boolean {
  const classes = Array.isArray(properties.className) ? properties.className : []
  return ATOMIC_TAGS.has(tagName) || classes.some((name) => MATH_CLASSES.has(String(name)))
}

function stamp(node: Root | RootContent, base: number) {
  if (node.type === "element") {
    const start = node.position?.start.offset
    const end = node.position?.end.offset
    if (start !== undefined && end !== undefined) {
      node.properties.dataSourceStart = base + start
      node.properties.dataSourceEnd = base + end
      if (atomic(node.tagName, node.properties)) node.properties.dataSourceAtomic = true
      if (node.tagName === "table") node.properties.dataSourceTable = true
    }
  }
  if ("children" in node) for (const child of node.children) stamp(child, base)
}

/** Marks every element drawn from Markdown with the source it came from, as
 * offsets `base` on from where its text starts, so a selection over the
 * drawn text copies back to the Markdown. */
export function rehypeSourceSpans({ base }: { base: number }) {
  return (tree: Root) => stamp(tree, base)
}

/** The marks `rehypeSourceSpans` left on `properties`, for a component that
 * draws its element as another to carry over. */
export function sourceAttributes(properties: Properties | undefined) {
  return {
    [SOURCE_START]: properties?.dataSourceStart as number | undefined,
    [SOURCE_END]: properties?.dataSourceEnd as number | undefined,
    [SOURCE_ATOMIC]: properties?.dataSourceAtomic === undefined ? undefined : true,
    [SOURCE_TABLE]: properties?.dataSourceTable === undefined ? undefined : true,
  }
}
