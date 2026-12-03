import { useEffect, useRef, useState } from "react"

import type { CanvasEdge, CanvasNode } from "@/graph/focus"
import { mount, type CanvasEvents, type Renderer } from "./render/cytoscape"

export type FocusCanvasProps = {
  nodes: readonly CanvasNode[]
  edges: readonly CanvasEdge[]
  /** The focus the canvas draws: a new one fits the view and keeps no position. */
  scope: string
  /** Changes when the reader asks to lay the canvas out again, dropping every pinned position. */
  layout: number
  /** Changes when the reader asks to fit the drawing to the view. */
  fit: number
  selected: ReadonlySet<string>
  events: CanvasEvents
  label: string
}

const structureOf = (nodes: readonly CanvasNode[], edges: readonly CanvasEdge[]) => JSON.stringify([nodes, edges.map(edge => edge.id)])

/** The focus drawn with Cytoscape. New nodes join where the drawn ones stay pinned, so expanding
 * one node moves nothing already on screen; `layout` lays everything out afresh. */
export default function FocusCanvas({ nodes, edges, scope, layout, fit, selected, events, label }: FocusCanvasProps) {
  const container = useRef<HTMLDivElement>(null)
  const renderer = useRef<Renderer | null>(null)
  const latest = useRef(events)
  latest.current = events
  const drawn = useRef({ structure: "", scope: "", layout: -1 })
  const [failed, setFailed] = useState(false)
  useEffect(() => {
    if (!container.current) return
    try {
      renderer.current = mount(container.current, { node: (id, add) => latest.current.node(id, add), expand: id => latest.current.expand(id) })
    } catch {
      setFailed(true)
      return
    }
    drawn.current = { structure: "", scope: "", layout: -1 }
    return () => {
      renderer.current?.destroy()
      renderer.current = null
    }
  }, [])
  useEffect(() => {
    const canvas = renderer.current
    if (!canvas) return
    const structure = structureOf(nodes, edges)
    const last = drawn.current
    if (structure !== last.structure || scope !== last.scope || layout !== last.layout) {
      const fresh = scope !== last.scope || layout !== last.layout
      canvas.setData(nodes, edges, fresh ? new Map() : canvas.positions(), fresh)
      drawn.current = { structure, scope, layout }
    }
    canvas.setTones(selected)
  }, [nodes, edges, scope, layout, selected])
  useEffect(() => { if (fit > 0) renderer.current?.fit() }, [fit])
  if (failed) return null
  return <div ref={container} role="img" aria-label={label} className="size-full min-h-48" data-testid="graph-canvas" />
}
