import { Graph, layout } from "@dagrejs/dagre"
import cytoscape, { type Core, type ElementDefinition, type StylesheetJson } from "cytoscape"

import { keepPinned, NODE_HEIGHT, nodeWidth, type Point } from "#web/graph/render/layout"
import type { MapEdge, MapNode } from "./map-model"

export type MapEvents = { select: (id: string) => void; open: (id: string) => void }

/** What the messaging map asks of its canvas. */
export interface MapRenderer {
  /** Draws the map, laying it out afresh and fitting it when `fresh`, else keeping every drawn node where it is. */
  draw(nodes: readonly MapNode[], edges: readonly MapEdge[], fresh: boolean): void
  /** Marks the selected element and the search matches without moving anything. */
  mark(selected: string | null, matched: ReadonlySet<string>): void
  fit(): void
  /** Brings `id` into view, animated unless the reader asked for reduced motion. */
  reveal(id: string, animate: boolean): void
  destroy(): void
}

const SELECTED = "selected"
const MATCHED = "matched"
const PADDING = 30
const MAX_FIT_ZOOM = 1.4
const MIN_ZOOM = 0.05
const MAX_ZOOM = 4
const EDGE_LABEL_LIMIT = 80
const REVEAL_MS = 250
const RANKS = { rankdir: "LR", nodesep: 26, ranksep: 80, edgesep: 8, marginx: 10, marginy: 10 }
const OK = "rgb(16, 185, 129)"
const WARN = "rgb(217, 119, 6)"

const shown = (node: MapNode) => (node.status ? `${node.label} · ${node.status}` : node.label)

type Palette = Record<"background" | "foreground" | "muted" | "border" | "primary" | "current" | "card" | "error", string>

/** `css` as the `rgb()` a canvas draws it in, since Cytoscape reads no newer colour syntax. */
function resolved(css: string): string {
  const context = document.createElement("canvas").getContext("2d")
  if (!context) return css
  context.fillStyle = css
  context.fillRect(0, 0, 1, 1)
  const [red, green, blue] = context.getImageData(0, 0, 1, 1).data
  return `rgb(${red}, ${green}, ${blue})`
}

function palette(): Palette {
  const style = getComputedStyle(document.documentElement)
  const color = (name: string) => resolved(style.getPropertyValue(name).trim() || "#888")
  return {
    background: color("--background"), foreground: color("--foreground"), muted: color("--muted-foreground"), border: color("--ring"),
    primary: color("--primary"), current: color("--graph-current"), card: color("--secondary"), error: color("--destructive"),
  }
}

function stylesheet(colors: Palette): StylesheetJson {
  return [
    {
      selector: "node",
      style: {
        shape: "round-rectangle", width: "data(width)", height: NODE_HEIGHT, label: "data(label)", "font-size": 11, color: colors.foreground,
        "background-color": colors.card, "border-width": 1, "border-color": colors.border, "text-valign": "center", "text-halign": "center",
        "text-max-width": "data(width)", "text-wrap": "ellipsis", "min-zoomed-font-size": 6,
      },
    },
    {
      selector: ":parent",
      style: {
        "background-opacity": 0.04, "background-color": colors.foreground, "border-style": "solid", "text-valign": "top", "text-halign": "center",
        "font-weight": "bold", padding: "8px", "text-margin-y": -2, color: colors.muted,
      },
    },
    { selector: "node.topic", style: { "border-color": colors.primary } },
    { selector: "node.pattern", style: { "border-style": "dashed", "font-style": "italic" } },
    { selector: "node.broadcast", style: { shape: "round-hexagon", "border-color": colors.primary } },
    { selector: "node.group, node.work", style: { shape: "barrel" } },
    { selector: "node.sender", style: { "border-width": 2, "font-weight": "bold" } },
    { selector: "node.muted", style: { color: colors.muted, "border-style": "dashed" } },
    { selector: "node.warn", style: { "border-color": WARN } },
    { selector: "node.ok", style: { "border-color": OK } },
    { selector: "node.error", style: { "border-color": colors.error, "border-width": 2 } },
    { selector: "node.more, node.missing", style: { "border-style": "dashed", color: colors.muted, "background-color": colors.background } },
    { selector: `node.${MATCHED}`, style: { "border-width": 2, "border-color": colors.primary } },
    { selector: `node.${SELECTED}`, style: { "border-width": 3, "border-color": colors.current, "font-weight": "bold" } },
    {
      selector: "edge",
      style: {
        width: 1.2, "curve-style": "bezier", "target-arrow-shape": "triangle", "arrow-scale": 0.7, "line-color": colors.border,
        "target-arrow-color": colors.border, "font-size": 9, "text-rotation": "autorotate", "text-background-opacity": 1,
        "text-background-color": colors.background, "text-background-padding": "1px", "min-zoomed-font-size": 7, color: colors.muted,
      },
    },
    { selector: "edge.labelled", style: { label: "data(label)" } },
    { selector: "edge.dashed", style: { "line-style": "dashed" } },
    { selector: "edge.ok", style: { "line-color": OK, "target-arrow-color": OK } },
    { selector: "edge.warn", style: { "line-color": WARN, "target-arrow-color": WARN } },
    { selector: "edge.error", style: { "line-color": colors.error, "target-arrow-color": colors.error } },
    { selector: `edge.${SELECTED}`, style: { width: 3, "line-color": colors.current, "target-arrow-color": colors.current } },
    { selector: "node:active, node:selected, edge:active", style: { "overlay-opacity": 0 } },
  ] as StylesheetJson
}

/** Dagre left to right with machines as clusters, so a machine's sessions sit together. A layout Dagre refuses falls
 * back to the same ranks without clusters. */
function laidOut(nodes: readonly MapNode[], edges: readonly MapEdge[]): Map<string, Point> {
  const parents = new Set(nodes.flatMap(node => (node.parent ? [node.parent] : [])))
  const leaves = nodes.filter(node => !parents.has(node.id))
  const attempt = (clusters: boolean) => {
    const graph = new Graph({ compound: clusters, multigraph: true })
    graph.setGraph(RANKS)
    for (const node of leaves) graph.setNode(node.id, { width: nodeWidth(shown(node)), height: NODE_HEIGHT })
    if (clusters) {
      for (const parent of parents) graph.setNode(parent, {})
      for (const node of leaves) if (node.parent) graph.setParent(node.id, node.parent)
    }
    for (const edge of edges) if (edge.source !== edge.target) graph.setEdge(edge.source, edge.target, {}, edge.id)
    layout(graph)
    return new Map(leaves.map(node => {
      const { x, y } = graph.node(node.id)
      return [node.id, { x, y }] as const
    }))
  }
  try {
    return attempt(true)
  } catch {
    return attempt(false)
  }
}

/** A Cytoscape canvas in `container` that tells `events` what the reader taps. */
export function mount(container: HTMLElement, events: MapEvents): MapRenderer {
  const cy: Core = cytoscape({ container, style: stylesheet(palette()), minZoom: MIN_ZOOM, maxZoom: MAX_ZOOM, boxSelectionEnabled: false, autounselectify: true })
  cy.on("tap", "node, edge", event => events.select(event.target.id()))
  cy.on("dbltap", "node", event => events.open(event.target.id()))
  const fit = () => {
    cy.fit(undefined, PADDING)
    if (cy.zoom() > MAX_FIT_ZOOM) cy.zoom({ level: MAX_FIT_ZOOM, renderedPosition: { x: cy.width() / 2, y: cy.height() / 2 } })
  }
  return {
    draw(nodes, edges, fresh) {
      const pinned = fresh ? new Map<string, Point>() : new Map(cy.nodes().map(node => [node.id(), { ...node.position() }]))
      const positions = keepPinned(laidOut(nodes, edges), pinned)
      const labelled = edges.length <= EDGE_LABEL_LIMIT
      const ordered = [...nodes].sort((a, b) => Number(!!a.parent) - Number(!!b.parent))
      const elements: ElementDefinition[] = [
        ...ordered.map(node => ({
          group: "nodes" as const,
          data: { id: node.id, parent: node.parent, label: shown(node), width: nodeWidth(shown(node)) },
          position: { ...positions.get(node.id) ?? { x: 0, y: 0 } },
          classes: [node.kind, node.tone].join(" "),
        })),
        ...edges.map(edge => ({
          group: "edges" as const,
          data: { id: edge.id, source: edge.source, target: edge.target, label: edge.label },
          classes: [edge.tone, edge.dashed ? "dashed" : "", labelled && edge.label ? "labelled" : ""].join(" ").trim(),
        })),
      ]
      const viewport = { zoom: cy.zoom(), pan: { ...cy.pan() } }
      cy.batch(() => {
        cy.elements().remove()
        cy.add(elements)
      })
      cy.resize()
      if (fresh) fit()
      else cy.viewport(viewport)
    },
    mark(selected, matched) {
      cy.batch(() => cy.elements().forEach(element => {
        element.toggleClass(SELECTED, element.id() === selected)
        element.toggleClass(MATCHED, matched.has(element.id()))
      }))
    },
    fit,
    reveal(id, animate) {
      const element = cy.getElementById(id)
      if (element.empty()) return
      if (animate) cy.animate({ center: { eles: element }, duration: REVEAL_MS })
      else cy.center(element)
    },
    destroy: () => cy.destroy(),
  }
}
