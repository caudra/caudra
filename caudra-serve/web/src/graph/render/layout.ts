import { Graph, layout } from "@dagrejs/dagre"

import type { CanvasEdge, CanvasNode } from "@/graph/focus"

export type Point = { x: number; y: number }

const CHAR_WIDTH = 6.2
const NODE_PAD = 24
export const NODE_HEIGHT = 18
const MAX_LABEL_CHARS = 30
const COLLISION_STEP = 22
const COLLISION_WIDTH = 60
const RANKS = { rankdir: "LR", nodesep: 6, ranksep: 50, edgesep: 4, marginx: 10, marginy: 10 }

export const nodeWidth = (label: string) => Math.min(label.length, MAX_LABEL_CHARS) * CHAR_WIDTH + NODE_PAD

/** Dagre left to right, then moved so `pinned` nodes keep their place and new ones stay clear of them. */
export function hierarchyLayout(nodes: readonly CanvasNode[], edges: readonly CanvasEdge[], pinned: ReadonlyMap<string, Point>): Map<string, Point> {
  const graph = new Graph({ multigraph: true })
  graph.setGraph(RANKS)
  for (const node of nodes) graph.setNode(node.id, { width: nodeWidth(node.label), height: NODE_HEIGHT })
  for (const edge of edges) if (edge.source !== edge.target) graph.setEdge(edge.source, edge.target, {}, edge.id)
  layout(graph)
  return keepPinned(new Map(nodes.map(node => {
    const { x, y } = graph.node(node.id)
    return [node.id, { x, y }]
  })), pinned)
}

/** `laid` shifted by the mean move that puts its pinned nodes back where `pinned` has them, every
 * other node pushed down until it clears the ones placed before it. */
export function keepPinned(laid: ReadonlyMap<string, Point>, pinned: ReadonlyMap<string, Point>): Map<string, Point> {
  const anchors = [...laid.keys()].filter(id => pinned.has(id))
  if (anchors.length === 0) return new Map(laid)
  const shift = anchors.reduce((sum, id) => ({ x: sum.x + pinned.get(id)!.x - laid.get(id)!.x, y: sum.y + pinned.get(id)!.y - laid.get(id)!.y }), { x: 0, y: 0 })
  const dx = shift.x / anchors.length
  const dy = shift.y / anchors.length
  const placed = new Map(anchors.map(id => [id, pinned.get(id)!]))
  const taken = [...placed.values()]
  for (const [id, point] of laid) {
    if (placed.has(id)) continue
    const moved = { x: point.x + dx, y: point.y + dy }
    while (taken.some(other => Math.abs(other.x - moved.x) < COLLISION_WIDTH && Math.abs(other.y - moved.y) < NODE_HEIGHT)) moved.y += COLLISION_STEP
    taken.push(moved)
    placed.set(id, moved)
  }
  return placed
}
