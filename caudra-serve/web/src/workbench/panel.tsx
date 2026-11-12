import { lazy, Suspense, useEffect, useState } from "react"

import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group"
import { CLEARED_SEARCH_LINK, type SearchLink } from "@/lib/layout"
import { nodeOf } from "@/lib/node"
import { MachineName } from "@/nodes/machine"
import { usePanel } from "@/router"
import { useApp } from "@/store"
import { CaudraPanel } from "./caudra-panel"
import { useHostedWorkbench, type HostedWorkbench } from "./editors"
import { useCaudraFilesView } from "./files-view-setting"
import { WithOpenEditors } from "./open-editors"
import type { PickerKind } from "./picker"
import { SourceControl } from "./source-control"
import { FileTree } from "./tree"
import { keyOf, useNoWorktreeReason, useShownFile, useWorktree } from "./use-worktree"
import { WorktreeChoice } from "./worktree-choice"
import "./workbench.css"

const Picker = lazy(() => import("./picker"))
const PROJECT = "project"
const CAUDRA = "caudra"
const VIEW_OPTION = "h-8 flex-1 rounded-none! text-xs text-muted-foreground not-first:border-l data-[state=on]:text-foreground pointer-coarse:h-11"

/** The session's worktree: its file tree or its changes, with quick open and search. */
export default function WorkbenchPanel() {
  const worktree = useWorktree()
  const online = useApp(state => state.connection === "online")
  const hosted = useHostedWorkbench(worktree && keyOf(worktree))
  const { panel } = usePanel()
  return <div className="workbench flex min-h-0 flex-1 flex-col">
    {!online ? <p className="wb-empty">Sign in to open the workbench.</p>
      : !worktree ? panel === "files" ? <WithOpenEditors><Unavailable /></WithOpenEditors> : <Unavailable />
      : !hosted ? <p className="wb-empty">Loading files…</p>
      : <WorktreePanel key={keyOf(worktree)} hosted={hosted} />}
  </div>
}

/** Why no worktree shows, and the projects and worktrees to pick one from. */
function Unavailable() {
  const reason = useNoWorktreeReason()
  const failed = useApp(state => state.projectsError !== null)
  const refreshProjects = useApp(state => state.refreshProjects)
  return <div className="flex min-h-0 flex-1 flex-col gap-2 p-2" data-testid="workbench-unavailable">
    {reason && <p className="px-2 pt-2 text-sm text-muted-foreground">{reason}</p>}
    {failed && <button className="wb-action self-start border" onClick={() => { void refreshProjects() }}>Refresh projects</button>}
    <WorktreeChoice />
  </div>
}

function WorktreePanel({ hosted }: { hosted: HostedWorkbench }) {
  const { worktree, workbench } = hosted
  const { panel, search, setPanel } = usePanel()
  const [picker, setPicker] = useState<{ kind: PickerKind; link?: SearchLink } | null>(null)
  const shownFile = useShownFile(worktree)
  const [caudraView, setCaudraView] = useCaudraFilesView()
  useEffect(() => {
    if (panel !== "files" || search.search === undefined) return
    setPicker({ kind: "search", link: search })
    setPanel("files", CLEARED_SEARCH_LINK)
  }, [panel, search.search])
  return <>
    <div className="flex min-h-11 shrink-0 items-center border-b px-2">
      <span className="min-w-0 flex-1 truncate px-1 text-xs text-muted-foreground" title={worktree.root}>{worktree.root.split("/").at(-1)}</span>
      <MachineName node={nodeOf(worktree)} />
      <button className="wb-action" onClick={() => setPicker({ kind: "quick" })}>Quick open</button>
      <button className="wb-action" onClick={() => setPicker({ kind: "search" })}>Search</button>
    </div>
    {workbench.watch && <p role="status" className="shrink-0 px-3 py-2 text-xs text-muted-foreground">{workbench.watch}</p>}
    {workbench.backupFailed && <p role="alert" className="wb-error">Browser draft backup is unavailable. Save your edits before reloading or changing the window layout.</p>}
    {workbench.error && <div className="flex shrink-0 items-center border-b"><p role="alert" className="wb-error min-w-0 flex-1">{workbench.error}</p><button className="wb-action" onClick={() => { void workbench.refresh() }}>Retry</button></div>}
    <div className={panel === "files" ? "flex min-h-0 flex-1 flex-col" : "hidden"} data-testid="workbench-files">
      <WithOpenEditors>
        <div className="flex shrink-0 border-y">
          <ToggleGroup type="single" role="radiogroup" aria-label="Files to show" spacing={0} className="w-full rounded-none" value={caudraView ? CAUDRA : PROJECT}
            onValueChange={value => { if (value) setCaudraView(value === CAUDRA) }}>
            <ToggleGroupItem value={PROJECT} className={VIEW_OPTION}>Project</ToggleGroupItem>
            <ToggleGroupItem value={CAUDRA} className={VIEW_OPTION}>Caudra</ToggleGroupItem>
          </ToggleGroup>
        </div>
        {caudraView
          ? <CaudraPanel hosted={hosted} shown={panel === "files"} />
          : <FileTree hosted={hosted} current={shownFile} shown={panel === "files"} />}
      </WithOpenEditors>
    </div>
    <div className={panel === "changes" ? "flex min-h-0 flex-1 flex-col" : "hidden"}><SourceControl hosted={hosted} shown={panel === "changes"} /></div>
    {picker && <Suspense fallback={null}><Picker kind={picker.kind} link={picker.link} close={() => setPicker(null)} /></Suspense>}
  </>
}
