import { lazy, Suspense, useEffect, useState } from "react"

import { AppMenu, DrawerToggle } from "#web/components/shell"
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { HelpButton } from "#web/docs/help-button"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { CLEARED_SEARCH_LINK, type PanelSelection, type SearchLink } from "#web/lib/layout"
import { baseName } from "@/lib/paths"
import { nodeOf } from "@/lib/node"
import { isSignedIn } from "#web/lib/server-status"
import { MachineName } from "#web/nodes/machine"
import { usePanel } from "#web/router"
import { useApp } from "@/store"
import { CaudraPanel } from "./caudra-panel"
import { useHostedWorkbench, type HostedWorkbench } from "./editors"
import { useCaudraFilesView } from "./files-view-setting"
import { WithOpenEditors } from "./open-editors"
import type { PickerKind } from "./picker"
import { SourceControl } from "./source-control"
import { notARepository } from "@/workbench/model"
import { FileTree } from "./tree"
import { keyOf, useNoWorktreeReason, useShownFile, useWorktree } from "./use-worktree"
import { WorktreeChoice } from "./worktree-choice"
import "./workbench.css"

const Picker = lazy(() => import("./picker"))
const PROJECT = "project"
const CAUDRA = "caudra"
const VIEW_OPTION = "h-6 px-3! text-xs text-muted-foreground data-[state=on]:text-foreground pointer-coarse:h-11"

/** The session's worktree: its file tree or its changes, with quick open and search. */
export default function WorkbenchPanel() {
  const worktree = useWorktree()
  const signedIn = useApp(isSignedIn)
  const hosted = useHostedWorkbench(worktree && keyOf(worktree))
  const { panel } = usePanel()
  return <div className="workbench flex min-h-0 flex-1 flex-col">
    {!signedIn ? <p className="wb-empty">Sign in to open the workbench.</p>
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
  const phone = usePhoneLayout()
  const { panel } = usePanel()
  return <div className="flex min-h-0 flex-1 flex-col gap-2 p-2" data-testid="workbench-unavailable">
    <div className="flex items-start">
      {phone && <DrawerToggle />}
      {reason && <p className="flex-1 px-2 pt-2 text-sm text-muted-foreground">{reason}</p>}
      {phone && <PhoneEnd panel={panel} />}
    </div>
    {failed && <button className="wb-action self-start border" onClick={() => { void refreshProjects() }}>Refresh projects</button>}
    <WorktreeChoice />
  </div>
}

/** On a phone, Files and Changes have no title row, so their help and the app menu sit in the panel. */
function PhoneEnd({ panel }: { panel: PanelSelection }) {
  if (panel !== "files" && panel !== "changes") return null
  return <div className="ml-auto flex">
    <HelpButton topic={panel} label={panel === "files" ? "Files" : "Changes"} />
    <AppMenu />
  </div>
}

function WorktreePanel({ hosted }: { hosted: HostedWorkbench }) {
  const { worktree, workbench } = hosted
  const { panel, search, setPanel } = usePanel()
  const [picker, setPicker] = useState<{ kind: PickerKind; link?: SearchLink } | null>(null)
  const shownFile = useShownFile(worktree)
  const [caudraView, setCaudraView] = useCaudraFilesView()
  const phone = usePhoneLayout()
  useEffect(() => {
    if (panel !== "files" || search.search === undefined) return
    setPicker({ kind: "search", link: search })
    setPanel("files", CLEARED_SEARCH_LINK)
  }, [panel, search.search])
  const viewToggle = <ToggleGroup type="single" role="radiogroup" aria-label="Files to show" variant="outline" size="sm" spacing={0} value={caudraView ? CAUDRA : PROJECT}
    onValueChange={value => { if (value) setCaudraView(value === CAUDRA) }}>
    <ToggleGroupItem value={PROJECT} className={VIEW_OPTION}>Project</ToggleGroupItem>
    <ToggleGroupItem value={CAUDRA} className={VIEW_OPTION}>Caudra</ToggleGroupItem>
  </ToggleGroup>
  return <>
    <div className="flex min-h-8 shrink-0 items-center border-b px-2">
      {phone && <DrawerToggle />}
      <span className="min-w-0 flex-1 truncate px-1 text-xs text-muted-foreground" title={worktree.root}>{worktree.root.split("/").at(-1)}</span>
      <MachineName node={nodeOf(worktree)} />
      <button className="wb-action" onClick={() => setPicker({ kind: "quick" })}>Quick open</button>
      <button className="wb-action" onClick={() => setPicker({ kind: "search" })}>Search</button>
      {phone && <PhoneEnd panel={panel} />}
    </div>
    {workbench.watch && <p role="status" className="shrink-0 px-3 py-2 text-xs text-muted-foreground">{workbench.watch}</p>}
    {workbench.backupFailed && <p role="alert" className="wb-error">Browser draft backup is unavailable. Save your edits before reloading or changing the window layout.</p>}
    {workbench.error && <div className="flex shrink-0 items-center border-b"><p role="alert" className="wb-error min-w-0 flex-1">{workbench.error}</p><button className="wb-action" onClick={() => { void workbench.refresh() }}>Retry</button></div>}
    <div className={panel === "files" ? "flex min-h-0 flex-1 flex-col" : "hidden"} data-testid="workbench-files">
      <WithOpenEditors>
        {caudraView
          ? <>
            <div className="flex min-h-8 shrink-0 items-center border-y px-2">{viewToggle}</div>
            <CaudraPanel hosted={hosted} shown={panel === "files"} />
          </>
          : <FileTree hosted={hosted} current={shownFile} shown={panel === "files"} lead={viewToggle} />}
      </WithOpenEditors>
    </div>
    <div className={panel === "changes" ? "flex min-h-0 flex-1 flex-col" : "hidden"}>
      {worktree.folder
        ? <p className="wb-empty" data-testid="changes-outside-git">{notARepository(baseName(worktree.root))}</p>
        : <SourceControl hosted={hosted} shown={panel === "changes"} />}
    </div>
    {picker && <Suspense fallback={null}><Picker kind={picker.kind} link={picker.link} close={() => setPicker(null)} /></Suspense>}
  </>
}
