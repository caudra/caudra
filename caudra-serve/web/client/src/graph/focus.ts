import type { Focus, GraphNode, Outline } from "./schema"

export type FocusGroup = Focus["groups"]["items"][number]
export type Way = FocusGroup["way"]
/** A node of the focus canvas: an object, or the stand-in for a group's links not shown. */
export type CanvasNode = { id: string; label: string; tone: "root" | "default" | "more" }
export type CanvasEdge = { id: string; source: string; target: string; label: string; dashed: boolean }

const MORE_PREFIX = "more:"

/** What a person reads for `node`: its label, else its id. */
export function nodeName(node: Pick<GraphNode, "id" | "label">): string {
  return node.label ?? node.id
}

/** The label `outline` gives type or link type `id`, else the id. */
export function typeName(outline: Outline | null, id: string): string {
  const entry = outline?.types.find(type => type.id === id) ?? outline?.link_types.find(type => type.id === id)
  return entry?.label ?? id
}

/** The label `outline` gives prop `id`, else the id: a prop the schema never declared has none. */
export function propName(outline: Outline | null, id: string): string {
  return outline?.props.find(prop => prop.id === id)?.label ?? id
}

/** How a group of links reads from its anchor: the link type's label going out, and its inverse
 * label coming in, or the label marked as reversed when the type declares none. */
export function wayName(outline: Outline | null, linkType: string, way: Way): string {
  if (way === "out") return typeName(outline, linkType)
  const inverse = outline?.link_types.find(type => type.id === linkType)?.inverse_label
  return inverse ?? `← ${typeName(outline, linkType)}`
}

/** How many links of `group` the focus left out. */
export function hiddenCount(group: Pick<FocusGroup, "total" | "links">): number {
  return Math.max(0, group.total - group.links.length)
}

export function moreId(group: Pick<FocusGroup, "anchor" | "link_type" | "way">): string {
  return `${MORE_PREFIX}${group.way}:${group.link_type}:${group.anchor}`
}

export function isMore(id: string): boolean {
  return id.startsWith(MORE_PREFIX)
}

/** The canvas of `focus`, whose first root is `primary`: its roots, every object its groups list,
 * each link once in its own direction, and a dashed stand-in for each group's links not shown. */
export function focusCanvas(focus: Focus, outline: Outline | null, primary: string): { nodes: CanvasNode[]; edges: CanvasEdge[] } {
  const tone = (id: string) => (id === primary ? "root" : "default")
  const nodes = new Map<string, CanvasNode>(focus.roots.map(root => [root.id, { id: root.id, label: nodeName(root), tone: tone(root.id) }]))
  const edges = new Map<string, CanvasEdge>()
  for (const group of focus.groups.items) {
    const label = typeName(outline, group.link_type)
    for (const { link, node } of group.links) {
      if (!nodes.has(node.id)) nodes.set(node.id, { id: node.id, label: nodeName(node), tone: tone(node.id) })
      const [source, target] = group.way === "out" ? [group.anchor, node.id] : [node.id, group.anchor]
      if (!edges.has(link)) edges.set(link, { id: link, source, target, label, dashed: false })
    }
    const hidden = hiddenCount(group)
    if (hidden > 0) {
      const id = moreId(group)
      nodes.set(id, { id, label: `+${hidden}`, tone: "more" })
      edges.set(id, { id, source: group.anchor, target: id, label, dashed: true })
    }
  }
  return { nodes: [...nodes.values()], edges: [...edges.values()] }
}

/** `groups` by the node they start from, in the order the focus lists those nodes. */
export function groupsByAnchor(groups: readonly FocusGroup[]): Map<string, FocusGroup[]> {
  const byAnchor = new Map<string, FocusGroup[]>()
  for (const group of groups) byAnchor.set(group.anchor, [...byAnchor.get(group.anchor) ?? [], group])
  return byAnchor
}
