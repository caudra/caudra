import { lazy, Suspense, useEffect, useRef, useState, type ReactNode, type RefObject } from "react"
import { FileSearchIcon, MoreHorizontalIcon, SearchIcon } from "lucide-react"

import { AppMenu, DrawerToggle, Tipped } from "#web/components/shell"
import { Button } from "#web/components/ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuLabel, DropdownMenuRadioGroup, DropdownMenuRadioItem, DropdownMenuSeparator, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { HelpButton } from "#web/docs/help-button"
import { mediaQueryHook, usePhoneLayout } from "#web/hooks/use-mobile"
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
import { EditorItems, OpenEditors } from "./open-editors"
import type { PickerKind } from "./picker"
import { SectionStack } from "./section-stack"
import { SourceControl } from "./source-control"
import { Action } from "./source-control/parts"
import { notARepository } from "@/workbench/model"
import { FileTree } from "./tree"
import { keyOf, useNoWorktreeReason, useShownFile, useWorktree, worktreeRefOf } from "./use-worktree"
import { WorktreeChoice } from "./worktree-choice"
import "./workbench.css"

const Picker = lazy(() => import("./picker"))
const Outline = lazy(() => import("#web/intel/outline"))
const useNarrowPhone = mediaQueryHook("(max-width: 383px)")
const useCompactPhone = mediaQueryHook("(max-width: 351px)")
const HEADER_BUTTON = "size-7 pointer-coarse:size-11"
const PROJECT = "project"
const CAUDRA = "caudra"

/** The session's worktree: its file tree or its changes, with quick open and search. */
export default function WorkbenchPanel() {
  const worktree = useWorktree()
  const signedIn = useApp(isSignedIn)
  const hosted = useHostedWorkbench(worktree && keyOf(worktree))
  return <div className="workbench flex min-h-0 flex-1 flex-col">
    {!signedIn ? <p className="wb-empty">Sign in to open the workbench.</p>
      : !worktree ? <Unavailable />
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
      {panel === "files" && <FilesMenu />}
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

function FilesMenu({ children, trigger }: { children?: ReactNode; trigger?: RefObject<HTMLButtonElement | null> }) {
  const [editors, setEditors] = useState(false)
  return <>
    <DropdownMenu>
      <Tipped tip="Files menu" side="bottom">
        <DropdownMenuTrigger ref={trigger} asChild>
          <Button variant="ghost" size="icon-xs" aria-label="Files menu" className={HEADER_BUTTON}><MoreHorizontalIcon className="size-4" /></Button>
        </DropdownMenuTrigger>
      </Tipped>
      <DropdownMenuContent align="end" className="w-56" onCloseAutoFocus={event => {
        if (editors) event.preventDefault()
      }}>
        {children}
        <EditorItems show={() => setEditors(true)} />
      </DropdownMenuContent>
    </DropdownMenu>
    {editors && <OpenEditors dismiss={() => setEditors(false)} />}
  </>
}

function WorktreePanel({ hosted }: { hosted: HostedWorkbench }) {
  const { worktree, workbench } = hosted
  const { panel, search, setPanel } = usePanel()
  const [picker, setPicker] = useState<{ kind: PickerKind; link?: SearchLink } | null>(null)
  const shownFile = useShownFile(worktree)
  const [caudraView, setCaudraView] = useCaudraFilesView()
  const menu = useRef<HTMLButtonElement>(null)
  const switchingView = useRef(false)
  useEffect(() => {
    if (switchingView.current) menu.current?.focus()
    switchingView.current = false
  }, [caudraView])
  const phone = usePhoneLayout()
  const narrow = useNarrowPhone() && panel === "files"
  const compact = useCompactPhone() && panel === "files"
  const mod = /Mac|iPhone|iPad/.test(navigator.platform) ? "⌘" : "Ctrl+"
  useEffect(() => {
    if (panel !== "files" || search.search === undefined) return
    setPicker({ kind: "search", link: search })
    setPanel("files", CLEARED_SEARCH_LINK)
  }, [panel, search.search])
  const quick = () => setPicker({ kind: "quick" })
  const searchProject = () => setPicker({ kind: "search" })
  const header = (add?: ReactNode, options?: ReactNode) => <>
    <div className="@container/workbench flex min-h-8 shrink-0 items-center border-b px-1">
      {phone && <DrawerToggle />}
      <span className="min-w-0 flex-1 truncate px-1 text-xs text-muted-foreground" title={worktree.root}>
        {panel === "files" && caudraView && <span className="font-medium text-foreground">Caudra · </span>}{baseName(worktree.root)}
      </span>
      <MachineName node={nodeOf(worktree)} />
      {!narrow && <Action label="Quick open" detail={`${mod}P`} className={HEADER_BUTTON} onClick={quick}><FileSearchIcon className="size-4" /></Action>}
      {!compact && <Action label="Search" detail={`${mod}Shift+F`} className={HEADER_BUTTON} onClick={searchProject}><SearchIcon className="size-4" /></Action>}
      {add}
      {panel === "files" && <FilesMenu trigger={menu}>
        {narrow && <DropdownMenuItem onSelect={quick}><FileSearchIcon />Quick open</DropdownMenuItem>}
        {compact && <DropdownMenuItem onSelect={searchProject}><SearchIcon />Search</DropdownMenuItem>}
        <DropdownMenuLabel>Files to show</DropdownMenuLabel>
        <DropdownMenuRadioGroup aria-label="Files to show" value={caudraView ? CAUDRA : PROJECT} onValueChange={value => {
          switchingView.current = (value === CAUDRA) !== caudraView
          setCaudraView(value === CAUDRA)
        }}>
          <DropdownMenuRadioItem value={PROJECT}>Project</DropdownMenuRadioItem>
          <DropdownMenuRadioItem value={CAUDRA}>Caudra</DropdownMenuRadioItem>
        </DropdownMenuRadioGroup>
        <DropdownMenuSeparator />
        {options && <>{options}<DropdownMenuSeparator /></>}
      </FilesMenu>}
      {phone && <PhoneEnd panel={panel} />}
    </div>
    {workbench.watch && <p role="status" className="shrink-0 px-3 py-2 text-xs text-muted-foreground">{workbench.watch}</p>}
    {workbench.backupFailed && <p role="alert" className="wb-error">Browser draft backup is unavailable. Save your edits before reloading or changing the window layout.</p>}
    {workbench.error && <div className="flex shrink-0 items-center border-b"><p role="alert" className="wb-error min-w-0 flex-1">{workbench.error}</p><button className="wb-action" onClick={() => { void workbench.refresh() }}>Retry</button></div>}
  </>
  return <>
    <div className={panel === "files" ? "flex min-h-0 flex-1 flex-col" : "hidden"} data-testid="workbench-files">
      <SectionStack id="caudra-files-outline" sections={[
        { id: "files-body", title: "Files", fixed: true, render: () => caudraView
          ? <>{panel === "files" && header()}<CaudraPanel hosted={hosted} shown={panel === "files"} /></>
          : <FileTree hosted={hosted} current={shownFile} shown={panel === "files"} header={panel === "files" ? header : undefined} /> },
        { id: "outline", title: "Outline", defaultSize: "25%", defaultCollapsed: true, render: (open, toggle) => <>
          <button className="wb-action flex min-h-[22px] shrink-0 items-center px-2 text-left text-xs font-semibold pointer-coarse:min-h-11" aria-expanded={open} onClick={toggle}>Outline</button>
          {open && <Suspense fallback={null}><Outline worktree={worktreeRefOf(worktree)} /></Suspense>}
        </> },
      ]} />
    </div>
    <div className={panel === "changes" ? "flex min-h-0 flex-1 flex-col" : "hidden"}>
      {panel === "changes" && header()}
      {worktree.folder
        ? <p className="wb-empty" data-testid="changes-outside-git">{notARepository(baseName(worktree.root))}</p>
        : <SourceControl hosted={hosted} shown={panel === "changes"} />}
    </div>
    {picker && <Suspense fallback={null}><Picker kind={picker.kind} link={picker.link} close={() => setPicker(null)} /></Suspense>}
  </>
}
