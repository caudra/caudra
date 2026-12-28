import { lazy, Suspense, useMemo, useState } from "react"
import { Maximize2Icon, PlusIcon, RefreshCwIcon, XIcon } from "lucide-react"

import { Sticky, StickyStack } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import type { GraphClient } from "@/graph/client"
import { focusCanvas, groupsByAnchor, hiddenCount, isMore, nodeName, wayName } from "@/graph/focus"
import type { GraphNode, GraphTarget, Outline, View } from "@/graph/schema"
import {
  COLLAPSE, EXPAND, FIT, FOCUS_CANVAS, FOCUS_LABEL, LOADING_CANVAS, MORE_THAN_SHOWN, moreLinks, NO_LINKS, PICK_FOCUS, RELAYOUT, SHOW_MORE, TRY_AGAIN,
} from "./graph-words"
import { shown, useRead } from "./use-read"

const FocusCanvas = lazy(() => import("./focus-canvas"))

const GROUP_CAP = 12
const MAX_GROUP_CAP = 50
const ITEM = "min-w-0 flex-1 truncate rounded px-2 py-0.5 text-left hover:bg-accent aria-pressed:bg-accent aria-pressed:font-medium focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:py-2.5"

type FocusProps = {
  graph: GraphClient
  target: GraphTarget
  view: View
  scope: string
  outline: Outline | null
  focus: string | undefined
  expanded: readonly string[]
  selected: readonly string[]
  select: (id: string, add: boolean) => void
  expand: (id: string) => void
  collapse: (id: string) => void
}

/** The links around the focus, grouped by the node they start from, their type and the way they
 * run, beside a canvas of the same. A second hop comes only from expanding one node, and the nodes
 * on the canvas keep their places when it does. */
export function FocusPane({ graph, target, view, scope, outline, focus, expanded, selected, select, expand, collapse }: FocusProps) {
  const [cap, setCap] = useState(GROUP_CAP)
  const [nonce, setNonce] = useState(0)
  const [layout, setLayout] = useState(0)
  const [fit, setFit] = useState(0)
  const roots = focus === undefined ? [] : [focus, ...expanded.filter(id => id !== focus)]
  const read = useRead(roots.length ? JSON.stringify([scope, roots, cap, nonce]) : null, signal => graph.focus(target, { roots, hops: 1, cap, view }, { signal }))
  const answer = shown(read)
  const canvas = useMemo(() => (answer && focus ? focusCanvas(answer, outline, focus) : null), [answer, outline, focus])
  const chosen = useMemo(() => new Set(selected), [selected])
  if (focus === undefined) return <p className="wb-empty">{PICK_FOCUS}</p>
  const names = new Map<string, GraphNode>(answer?.roots.map(root => [root.id, root]) ?? [])
  const byAnchor = groupsByAnchor(answer?.groups.items ?? [])
  const pick = (id: string, add: boolean) => { if (isMore(id)) setCap(MAX_GROUP_CAP); else select(id, add) }
  return <section aria-label={FOCUS_LABEL} className="flex min-h-0 flex-1 flex-col @3xl:flex-row" data-testid="graph-focus">
    <div className="min-h-0 overflow-y-auto border-b p-2 text-sm [--sticky-inset:-0.5rem] @3xl:w-72 @3xl:shrink-0 @3xl:border-r @3xl:border-b-0">
      {read.kind === "failed" && <div role="alert" className="wb-error">{read.error} <Button size="xs" variant="outline" onClick={() => setNonce(value => value + 1)}>{TRY_AGAIN}</Button></div>}
      {roots.filter(id => names.has(id)).map(anchor => {
        const groups = byAnchor.get(anchor) ?? []
        const node = names.get(anchor)!
        return <section key={anchor} aria-labelledby={`focus-${anchor}`} className="mb-3">
          <StickyStack className="z-20 -mx-2 flex items-center gap-1 px-2" header={<>
            <h3 id={`focus-${anchor}`} className="min-w-0 flex-1 truncate px-2 font-medium">
              <button type="button" className={ITEM} aria-pressed={chosen.has(anchor)} onClick={event => select(anchor, event.shiftKey)}>{nodeName(node)}</button>
            </h3>
            {anchor !== focus && <Button size="icon-xs" variant="ghost" className="pointer-coarse:size-11" aria-label={`${COLLAPSE} ${nodeName(node)}`} title={COLLAPSE} onClick={() => collapse(anchor)}><XIcon /></Button>}
          </>}>
            {groups.length === 0 && <p className="px-2 text-xs text-muted-foreground">{NO_LINKS}</p>}
            {groups.map(group => {
              const heading = `${wayName(outline, group.link_type, group.way)} (${group.total.toLocaleString()})`
              const hidden = hiddenCount(group)
              return <div key={`${group.link_type}:${group.way}`} className="mt-1">
                <Sticky className="-mx-2 px-4"><h4 className="text-xs text-muted-foreground">{heading}</h4></Sticky>
                <ul aria-label={heading} className="ml-2 border-l pl-1">
                  {group.links.map(({ link, node: neighbour }) => <li key={link} className="flex items-center gap-0.5">
                    <button type="button" className={ITEM} aria-pressed={chosen.has(neighbour.id)} onClick={event => select(neighbour.id, event.shiftKey || event.metaKey || event.ctrlKey)}>{nodeName(neighbour)}</button>
                    {!roots.includes(neighbour.id) && <Button size="icon-xs" variant="ghost" className="pointer-coarse:size-11" aria-label={`${EXPAND} ${nodeName(neighbour)}`} title={EXPAND} onClick={() => expand(neighbour.id)}><PlusIcon /></Button>}
                  </li>)}
                  {hidden > 0 && <li className="px-2 text-xs text-muted-foreground">
                    {cap < MAX_GROUP_CAP ? <button type="button" className="underline underline-offset-2 pointer-coarse:py-2.5" onClick={() => setCap(MAX_GROUP_CAP)}>{moreLinks(hidden)} · {SHOW_MORE}</button> : `${moreLinks(hidden)}. ${MORE_THAN_SHOWN}`}
                  </li>}
                </ul>
              </div>
            })}
          </StickyStack>
        </section>
      })}
    </div>
    <div className="relative flex min-h-64 min-w-0 flex-1 flex-col">
      <div className="absolute top-1 right-1 z-10 flex gap-1">
        <Button size="icon-xs" variant="outline" className="pointer-coarse:size-11" aria-label={RELAYOUT} title={RELAYOUT} onClick={() => setLayout(value => value + 1)}><RefreshCwIcon /></Button>
        <Button size="icon-xs" variant="outline" className="pointer-coarse:size-11" aria-label={FIT} title={FIT} onClick={() => setFit(value => value + 1)}><Maximize2Icon /></Button>
      </div>
      {canvas && <Suspense fallback={<p className="wb-empty">{LOADING_CANVAS}</p>}>
        <FocusCanvas nodes={canvas.nodes} edges={canvas.edges} scope={`${scope}:${focus}`} layout={layout} fit={fit} selected={chosen}
          label={`${FOCUS_CANVAS}: ${nodeName(names.get(focus) ?? { id: focus, label: null })}`} events={{ node: pick, expand: id => { if (!isMore(id)) expand(id) } }} />
      </Suspense>}
    </div>
  </section>
}
