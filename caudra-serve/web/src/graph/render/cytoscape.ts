import cytoscape, { type Core, type ElementDefinition, type EventObject, type StylesheetJson } from "cytoscape"

import type { CanvasEdge, CanvasNode } from "@/graph/focus"
import { hierarchyLayout, NODE_HEIGHT, nodeWidth, type Point } from "./layout"

export type Tone = CanvasNode["tone"] | "selected"
export type CanvasEvents = { node: (id: string, add: boolean) => void; expand: (id: string) => void }

/** What the focus canvas asks of its renderer. */
export interface Renderer {
  /** Draws `nodes` and `edges`, keeping each of `pinned` where it is, and fits them when `fit`. */
  setData(nodes: readonly CanvasNode[], edges: readonly CanvasEdge[], pinned: ReadonlyMap<string, Point>, fit: boolean): void
  /** Marks `selected` among the drawn nodes and links, leaving the rest as `setData` drew them. */
  setTones(selected: ReadonlySet<string>): void
  positions(): Map<string, Point>
  fit(): void
  destroy(): void
}

const SELECTED = "selected"
const PADDING = 30
const MAX_FIT_ZOOM = 1.6
const MIN_ZOOM = 0.05
const MAX_ZOOM = 4
const EDGE_LABEL_LIMIT = 120

type Palette = Record<"background" | "foreground" | "muted" | "border" | "primary" | "primaryForeground" | "current" | "card", string>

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
    primary: color("--primary"), primaryForeground: color("--primary-foreground"), current: color("--graph-current"), card: color("--secondary"),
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
    { selector: "node.root", style: { "background-color": colors.primary, "border-color": colors.primary, color: colors.primaryForeground, "font-weight": "bold" } },
    { selector: `node.${SELECTED}`, style: { "border-width": 2, "border-color": colors.current, "font-weight": "bold" } },
    { selector: "node.more", style: { "border-style": "dashed", color: colors.muted, "background-color": colors.background } },
    {
      selector: "edge",
      style: {
        width: 1, "curve-style": "bezier", "target-arrow-shape": "triangle", "arrow-scale": 0.6, "line-color": colors.border,
        "target-arrow-color": colors.border, "font-size": 9, "text-rotation": "autorotate", "text-background-opacity": 1,
        "text-background-color": colors.background, "text-background-padding": "1px", "min-zoomed-font-size": 7, color: colors.muted,
      },
    },
    { selector: "edge.labelled", style: { label: "data(label)" } },
    { selector: "edge.dashed", style: { "line-style": "dashed", "target-arrow-shape": "none" } },
    { selector: `edge.${SELECTED}`, style: { width: 2.5, "line-color": colors.current, "target-arrow-color": colors.current } },
    { selector: "node:active, node:selected", style: { "overlay-opacity": 0 } },
  ] as StylesheetJson
}

const additive = (event: EventObject) => {
  const pointer = event.originalEvent as MouseEvent | undefined
  return Boolean(pointer && (pointer.shiftKey || pointer.metaKey || pointer.ctrlKey))
}

/** A Cytoscape canvas in `container` that tells `events` what the reader taps. */
export function mount(container: HTMLElement, events: CanvasEvents): Renderer {
  const cy: Core = cytoscape({ container, style: stylesheet(palette()), minZoom: MIN_ZOOM, maxZoom: MAX_ZOOM, boxSelectionEnabled: false, autounselectify: true })
  cy.on("tap", "node", event => events.node(event.target.id(), additive(event)))
  cy.on("dbltap", "node", event => events.expand(event.target.id()))
  cy.on("tap", "edge", event => events.node(event.target.id(), additive(event)))
  const fit = () => {
    cy.fit(undefined, PADDING)
    if (cy.zoom() > MAX_FIT_ZOOM) cy.zoom({ level: MAX_FIT_ZOOM, renderedPosition: { x: cy.width() / 2, y: cy.height() / 2 } })
  }
  return {
    setData(nodes, edges, pinned, refit) {
      const positions = hierarchyLayout(nodes, edges, pinned)
      const labelled = edges.length <= EDGE_LABEL_LIMIT
      const elements: ElementDefinition[] = [
        ...nodes.map(node => ({ group: "nodes" as const, data: { id: node.id, label: node.label, width: nodeWidth(node.label) - 8 }, position: { ...positions.get(node.id) ?? { x: 0, y: 0 } }, classes: node.tone })),
        ...edges.map(edge => ({ group: "edges" as const, data: { id: edge.id, source: edge.source, target: edge.target, label: edge.label }, classes: [edge.dashed ? "dashed" : "", labelled ? "labelled" : ""].join(" ").trim() })),
      ]
      const viewport = { zoom: cy.zoom(), pan: { ...cy.pan() } }
      cy.batch(() => {
        cy.elements().remove()
        cy.add(elements)
      })
      cy.resize()
      if (refit) fit()
      else cy.viewport(viewport)
    },
    setTones(selected) {
      cy.batch(() => cy.elements().forEach(element => { element.toggleClass(SELECTED, selected.has(element.id())) }))
    },
    positions: () => new Map(cy.nodes().map(node => [node.id(), { ...node.position() }])),
    fit,
    destroy: () => cy.destroy(),
  }
}
