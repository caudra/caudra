import { useState } from "react"
import { useDefaultLayout, usePanelRef } from "react-resizable-panels"

import { ResizableHandle, ResizablePanel, ResizablePanelGroup } from "@/components/ui/resizable"
import { useTouchTargets } from "@/hooks/use-mobile"
import type { HostedWorkbench } from "../editors"
import { ChangesSection } from "./changes"
import { GraphSection } from "./graph"
import { useGitRunner, useRefs } from "./use-git"

const ROW_PX = 22
const TOUCH_PX = 44
const MIN_ROWS = 4
/** The storage id of the split between Changes and the Graph, which every worktree shares. */
export const SPLIT_LAYOUT = "caudra-scm-split"

/** The worktree's source control: its changes above its commit graph, each
 * collapsible to its header, with a handle to resize them that the page remembers. */
export function SourceControl({ hosted }: { hosted: HostedWorkbench }) {
  const { workbench, client } = hosted
  const git = useGitRunner(hosted)
  const refs = useRefs(client, workbench.batch, git.generation)
  const header = useTouchTargets() ? TOUCH_PX : ROW_PX
  const layout = useDefaultLayout({ id: SPLIT_LAYOUT })
  const changes = usePanelRef()
  const graph = usePanelRef()
  const [changesOpen, setChangesOpen] = useState(true)
  const [graphOpen, setGraphOpen] = useState(true)
  const toggle = (panel: typeof changes) => { if (panel.current?.isCollapsed()) panel.current.expand(); else panel.current?.collapse() }
  const sizes = { collapsible: true, collapsedSize: `${header}px`, minSize: `${header + MIN_ROWS * ROW_PX}px` }
  return <ResizablePanelGroup orientation="vertical" className="min-h-0 flex-1" defaultLayout={layout.defaultLayout} onLayoutChanged={layout.onLayoutChanged}>
    <ResizablePanel id="changes" panelRef={changes} defaultSize="60%" {...sizes} className="flex flex-col" onResize={() => setChangesOpen(!changes.current?.isCollapsed())}>
      <ChangesSection hosted={hosted} git={git} refs={refs} open={changesOpen} toggle={() => toggle(changes)} className="flex-1" />
    </ResizablePanel>
    <ResizableHandle aria-label="Resize Changes and Graph" />
    <ResizablePanel id="graph" panelRef={graph} defaultSize="40%" {...sizes} className="flex flex-col" onResize={() => setGraphOpen(!graph.current?.isCollapsed())}>
      <GraphSection hosted={hosted} git={git} refs={refs} open={graphOpen} toggle={() => toggle(graph)} className="flex-1" />
    </ResizablePanel>
  </ResizablePanelGroup>
}
