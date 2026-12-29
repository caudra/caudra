import { lazy, Suspense, useContext, useEffect, useEffectEvent, useRef, useState, type ComponentProps, type RefObject } from "react"
import { AppWindowIcon, BookOpenIcon, FileIcon, GitBranchIcon, LayersIcon, ListTreeIcon, XIcon } from "lucide-react"
import { Outlet } from "@tanstack/react-router"
import { usePanelRef } from "react-resizable-panels"
import { toast } from "sonner"

import { CenterArea } from "#web/center/center-area"
import { isWorktreeTab, tabId, worktreeKey } from "@/center/model"
import { AppSidebar } from "#web/components/app-sidebar"
import { Region } from "#web/components/region"
import { AppMenu, DrawerToggle } from "#web/components/shell"
import { Button } from "#web/components/ui/button"
import { ResizableHandle, ResizablePanel, ResizablePanelGroup } from "#web/components/ui/resizable"
import { useSidebar } from "#web/components/ui/sidebar"
import { Tooltip, TooltipContent, TooltipTrigger } from "#web/components/ui/tooltip"
import { HelpButton, isHelpTopic } from "#web/docs/help-button"
import { DocsLinks } from "#web/docs/links"
import { useDocsNavigation } from "#web/docs/navigation"
import { errorMessage } from "@/lib/error-message"
import { isEdgeSwipe, type Point } from "#web/lib/edge-swipe"
import { draggedWidths, PANEL_IDS, readLayout, saveLayout, SIDEBAR_RAIL_PX, type PanelSelection } from "#web/lib/layout"
import { undoToast } from "#web/lib/toast"
import { NewCount, useNewArtifacts, withNewCount } from "#web/media/new-artifacts"
import { useAddress, useCloseFleetDocs, useFleetDocs, useFleetShown, usePanel, useSpacePageShown } from "#web/router"
import { StoreContext, useApp } from "@/store"
import { useCaudraFilesView } from "#web/workbench/files-view-setting"
import { fileLocation, pathBelow } from "@/workbench/model"
import { openInCaudraFolder } from "#web/workbench/open"
import { useWorktree, worktreeRefOf } from "#web/workbench/use-worktree"

const WorkbenchPanel = lazy(() => import("#web/workbench/panel"))
const WorkbenchHosts = lazy(() => import("#web/workbench/hosts"))
const ArtifactsPanel = lazy(() => import("#web/media/artifacts-panel"))
const OrchestrationPanel = lazy(() => import("#web/orchestration/panel"))
const DocsPanel = lazy(() => import("#web/docs/panel"))
export const PANELS = {
  chat: { label: "Tabs", icon: AppWindowIcon },
  files: { label: "Files", icon: FileIcon },
  changes: { label: "Changes", icon: GitBranchIcon },
  preview: { label: "Artifacts", icon: LayersIcon },
  tasks: { label: "Tasks", icon: ListTreeIcon },
  docs: { label: "Docs", icon: BookOpenIcon },
} as const
const PHONE_PANELS: PanelSelection[] = ["chat", "files", "changes", "preview", "tasks"]
const PANEL_BUTTON = "min-h-9 min-w-9 rounded-none pointer-coarse:min-h-11 pointer-coarse:min-w-11"
const OPEN_DIALOG = '[role="dialog"], [role="alertdialog"]'
const PHONE_TAB_BAR = { Start: DrawerToggle, End: AppMenu }

type TabFit = "full" | "labels" | "icons"

/** The chats, which stay as they are behind a page of a space. */
function Center({ page, phone = false }: { page: boolean; phone?: boolean }) {
  return (
    <>
      <div className={page ? "hidden" : "contents"}>{phone ? <CenterArea flat edges={PHONE_TAB_BAR} /> : <CenterArea />}</div>
      {page && <Outlet />}
    </>
  )
}

function PhoneNavigation({ page }: { page: boolean }) {
  const { panel, setPanel } = usePanel()
  return <nav aria-label="Workspace" className="bottom-bar flex shrink-0 border-t bg-background">
    {PHONE_PANELS.map((id) => <PanelTab key={id} id={id} phone current={!page && panel === id} select={() => setPanel(id)} />)}
  </nav>
}

/** The desktop tabs drop their icons, then their labels, only when a hidden ruler of
 * the same tabs shows the row would not fit beside the panel's buttons. */
function PanelNavigation() {
  const { panel, setPanel } = usePanel()
  const nav = useRef<HTMLElement>(null)
  const full = useRef<HTMLDivElement>(null)
  const labels = useRef<HTMLDivElement>(null)
  const fit = useTabFit(nav, full, labels)
  const ruler = (rowFit: TabFit) => PANEL_IDS.map((id) => <TabButton key={id} id={id} fit={rowFit} current={panel === id} />)
  return <nav ref={nav} aria-label="Right panel" className="flex min-w-0 flex-1 overflow-x-auto">
    {PANEL_IDS.map((id) => <PanelTab key={id} id={id} fit={fit} current={panel === id} select={() => setPanel(id)} />)}
    <div aria-hidden inert className="invisible absolute h-0 w-0 overflow-hidden">
      <div ref={full} className="flex w-max">{ruler("full")}</div>
      <div ref={labels} className="flex w-max">{ruler("labels")}</div>
    </div>
  </nav>
}

/** Which parts of the tabs fit in `nav`: icons and labels when the `full` ruler does, else
 * labels when the `labels` ruler does, else icons. A collapsed panel keeps the last fit. */
function useTabFit(nav: RefObject<HTMLElement | null>, full: RefObject<HTMLElement | null>, labels: RefObject<HTMLElement | null>) {
  const [fit, setFit] = useState<TabFit>("full")
  useEffect(() => {
    const room = nav.current
    const withIcons = full.current
    const withoutIcons = labels.current
    if (!room || !withIcons || !withoutIcons) return
    const observer = new ResizeObserver(() => {
      const width = room.getBoundingClientRect().width
      if (width === 0) return
      setFit(width >= withIcons.getBoundingClientRect().width ? "full" : width >= withoutIcons.getBoundingClientRect().width ? "labels" : "icons")
    })
    for (const element of [room, withIcons, withoutIcons]) observer.observe(element)
    return () => observer.disconnect()
  }, [nav, full, labels])
  return fit
}

function TabButton({ id, phone = false, fit = "full", current, ...button }: ComponentProps<"button"> & { id: PanelSelection; phone?: boolean; fit?: TabFit; current: boolean }) {
  const { icon: Icon, label } = PANELS[id]
  const count = useNewCount(id)
  return <button {...button} aria-current={current ? "page" : undefined}
    className={`relative flex min-w-11 items-center justify-center gap-1 px-2 text-xs hover:bg-accent focus-visible:outline-2 focus-visible:outline-ring ${phone ? "min-h-11 flex-1" : "min-h-9 shrink-0 border-b-2 pointer-coarse:min-h-11"} ${current ? "border-primary bg-accent font-medium text-foreground" : "border-transparent text-muted-foreground"}`}>
    <Icon className={fit === "labels" ? "hidden" : phone ? "size-5" : "size-4"} /><span className={phone ? "sr-only" : fit === "icons" ? "hidden" : undefined}>{label}</span>
    <NewCount count={count} inline={!phone && fit !== "icons"} />
  </button>
}

function useNewCount(panel: PanelSelection): number {
  const { length } = useNewArtifacts()
  return panel === "preview" ? length : 0
}

/** A desktop tab names itself in a tooltip while its label is hidden. */
function PanelTab({ id, phone = false, fit, current, select }: { id: PanelSelection; phone?: boolean; fit?: TabFit; current: boolean; select: () => void }) {
  const { label } = PANELS[id]
  const name = withNewCount(label, useNewCount(id))
  const [tip, setTip] = useState(false)
  const tab = <TabButton id={id} phone={phone} fit={fit} current={current} aria-label={name} onClick={select} />
  if (phone) return tab
  return <Tooltip open={tip && fit === "icons"} onOpenChange={setTip}>
    <TooltipTrigger asChild>{tab}</TooltipTrigger>
    <TooltipContent>{name}</TooltipContent>
  </Tooltip>
}

function RightPanel({ phone = false, workbenchLoaded }: { phone?: boolean; workbenchLoaded: boolean }) {
  const { panel, setPanel } = usePanel()
  const address = useAddress()
  const close = () => {
    setPanel("chat")
    undoToast("Panel closed", () => setPanel(panel))
  }
  return <section aria-label="Workspace panel" className="flex h-full min-h-0 min-w-0 flex-col">
    {!(phone && isWorkbenchPanel(panel)) && <div className="flex shrink-0 items-center border-b">
      {phone && <DrawerToggle />}
      {phone ? <h2 className="flex min-w-0 flex-1 items-center px-2 text-sm font-medium">{PANELS[panel].label}</h2> : <PanelNavigation />}
      {isHelpTopic(panel) && <HelpButton topic={panel} label={PANELS[panel].label} className={PANEL_BUTTON} />}
      <Button className={PANEL_BUTTON} variant="ghost" size="icon-sm" aria-label="Close panel" onClick={close}><XIcon /></Button>
      {phone && <AppMenu />}
    </div>}
    {workbenchLoaded && <div className={isWorkbenchPanel(panel) ? "flex min-h-0 flex-1 flex-col" : "hidden"}>
      <Region part="This panel" resetKey={address}>
        <Suspense fallback={<p className="p-6 text-sm text-muted-foreground">Loading workbench…</p>}><WorkbenchPanel /></Suspense>
      </Region>
    </div>}
    <Region part="This panel" resetKey={address}>
      {panel === "preview" && <Suspense fallback={<p className="p-6 text-sm text-muted-foreground">Loading artifacts…</p>}><ArtifactsPanel /></Suspense>}
      {panel === "tasks" && <Suspense fallback={<p className="p-6 text-sm text-muted-foreground">Loading tasks…</p>}><OrchestrationPanel /></Suspense>}
      {panel === "docs" && <Suspense fallback={<p className="p-6 text-sm text-muted-foreground">Loading docs…</p>}><DocsPanel /></Suspense>}
    </Region>
  </section>
}

/** The sidebar collapses to a rail of its buttons, and the right panel to nothing. Dragging the
 * sidebar's edge collapses and expands it too. */
function DesktopWorkspace({ workbenchLoaded, page }: { workbenchLoaded: boolean; page: boolean }) {
  const { open, setOpen } = useSidebar()
  const { panel, setPanel, sessionId } = usePanel()
  const sidebar = usePanelRef()
  const right = usePanelRef()
  const docs = useFleetDocs()
  const closeDocs = useCloseFleetDocs()
  const rightOpen = page ? docs : panel !== "chat"
  useEffect(() => {
    const saved = readLayout(localStorage, sessionId)
    if (open) sidebar.current?.resize(`${saved.sidebar}%`)
    else sidebar.current?.collapse()
    if (rightOpen) right.current?.resize(`${saved.right}%`)
    else right.current?.collapse()
  }, [sessionId, open, rightOpen])
  return <ResizablePanelGroup orientation="horizontal" onLayoutChanged={(layout, meta) => {
    if (!meta.isUserInteraction) return
    const railed = sidebar.current?.isCollapsed() ?? false
    saveLayout(localStorage, sessionId, draggedWidths(meta.requestedLayout ?? layout, railed))
    if (railed === open) setOpen(!railed)
    if (layout.right === 0 && rightOpen) { if (page) closeDocs(); else setPanel("chat") }
  }}>
    <ResizablePanel id="sidebar" panelRef={sidebar} defaultSize="20%" minSize="180px" maxSize="35%" collapsible collapsedSize={SIDEBAR_RAIL_PX}>
      <AppSidebar collapsible="none" className="w-full" />
    </ResizablePanel>
    <ResizableHandle aria-label="Resize sidebar" />
    <ResizablePanel id="chat" data-testid="chat-panel" minSize="300px" defaultSize={rightOpen ? "45%" : "80%"} className="flex min-h-0 flex-col"><main className="flex min-h-0 min-w-0 flex-1 flex-col"><Center page={page} /></main></ResizablePanel>
    <ResizableHandle aria-label="Resize right panel" disabled={!rightOpen} />
    <ResizablePanel id="right" panelRef={right} defaultSize={rightOpen ? "35%" : "0%"} minSize="240px" maxSize="65%" collapsible inert={!rightOpen}><RightPanel workbenchLoaded={workbenchLoaded} /></ResizablePanel>
  </ResizablePanelGroup>
}

function useSwipeBack(enabled: boolean, back: () => void) {
  const goBack = useEffectEvent(back)
  useEffect(() => {
    if (!enabled) return
    let start: Point | null = null
    const down = (event: TouchEvent) => {
      const touch = event.touches.length === 1 ? event.touches[0] : null
      start = touch && !document.querySelector(OPEN_DIALOG) ? { x: touch.clientX, y: touch.clientY } : null
    }
    const up = (event: TouchEvent) => {
      const touch = event.changedTouches[0]
      if (start && isEdgeSwipe(start, { x: touch.clientX, y: touch.clientY })) goBack()
      start = null
    }
    document.addEventListener("touchstart", down, { passive: true })
    document.addEventListener("touchend", up, { passive: true })
    return () => {
      document.removeEventListener("touchstart", down)
      document.removeEventListener("touchend", up)
    }
  }, [enabled])
}

/** Opens the tab a `?file=` or `?diff=` link names in the session's
 * worktree, then drops it from the address. An absolute path outside the
 * worktree opens from the Caudra folder that holds it, such as the project's
 * scratch directory. A phone shows the tab. A file the link presents stays in
 * the address while Present shows it, and its tab opens when it is not open
 * already, and comes forward when it is. */
function useFileLinks(phone: boolean) {
  const { search, panel, setPanel } = usePanel()
  const worktree = useWorktree()
  const store = useContext(StoreContext)!
  const openFile = useApp((state) => state.openFile)
  const openDiff = useApp((state) => state.openDiff)
  const focusCenterTab = useApp((state) => state.focusCenterTab)
  const presentedPath = search.present === undefined || search.file === undefined || worktree === null ? null : pathBelow(worktree.root, fileLocation(search.file).path)
  const presented = presentedPath === null || worktree === null ? null : { path: presentedPath, tree: worktreeKey(worktreeRefOf(worktree)) }
  const presentedOpen = useApp((state) => presented !== null && Object.values(state.center.tabs).some((tab) => tab.kind === "file" && tab.path === presented.path && worktreeKey(tab) === presented.tree))
  const follow = useEffectEvent(() => {
    if (worktree === null || (search.file === undefined && search.diff === undefined)) return
    const ref = worktreeRefOf(worktree)
    if (presented !== null && presentedOpen) focusCenterTab(tabId({ kind: "file", ...ref, path: presented.path }))
    else if (search.file !== undefined) {
      const { path, line } = fileLocation(search.file)
      const options = presented === null ? { line } : {}
      const below = pathBelow(worktree.root, path)
      if (below !== null) openFile(ref, below, options)
      else openInCaudraFolder(store.getState(), worktree, path, options).catch((error: unknown) => toast.error(errorMessage(error)))
    }
    if (search.diff !== undefined) openDiff(ref, search.diff, search.staged ? "staged" : "working")
    setPanel(phone ? "chat" : panel, { file: presented === null ? undefined : search.file, diff: undefined, staged: undefined })
  })
  useEffect(() => follow(), [search.file, search.diff, search.staged, worktree])
}

/** Whether the Files or Changes panel has opened on this page. */
function useWorkbenchVisited(panel: PanelSelection): boolean {
  const [visited, setVisited] = useState(isWorkbenchPanel(panel))
  useEffect(() => { if (isWorkbenchPanel(panel)) setVisited(true) }, [panel])
  return visited
}

function isWorkbenchPanel(panel: PanelSelection): boolean {
  return panel === "files" || panel === "changes"
}

export function Workspace() {
  const { isMobile, setOpenMobile } = useSidebar()
  const { panel, setPanel, sessionId } = usePanel()
  const workbenchVisited = useWorkbenchVisited(panel)
  const tabbed = useApp((state) => Object.values(state.center.tabs).some(isWorktreeTab))
  const [caudraView] = useCaudraFilesView()
  useFileLinks(isMobile)
  useEffect(() => { saveLayout(localStorage, sessionId, { panel }) }, [sessionId, panel])
  useEffect(() => { if (sessionId !== null) setOpenMobile(false) }, [sessionId, setOpenMobile])
  const fleet = useFleetShown()
  const page = useSpacePageShown()
  const docs = useFleetDocs()
  const pageOnly = page && !docs
  const chat = page ? pageOnly : panel === "chat"
  useSwipeBack(isMobile && !fleet, () => chat ? setOpenMobile(true) : setPanel("chat"))
  const { open } = useDocsNavigation()
  return <DocsLinks.Provider value={open}>
    {isMobile ? <>
      <AppSidebar />
      <main className={chat ? "flex min-h-0 flex-1 flex-col" : "hidden"}><Center page={page} phone /></main>
      <div className={chat ? "hidden" : "min-h-0 flex-1"}><RightPanel phone workbenchLoaded={workbenchVisited} /></div>
      <PhoneNavigation page={page} />
    </> : <div className="min-h-0 flex-1"><DesktopWorkspace workbenchLoaded={workbenchVisited} page={page} /></div>}
    {(workbenchVisited || tabbed) && <Suspense fallback={null}>
      <WorkbenchHosts withCurrent={workbenchVisited} surfaces={{ panel: isWorkbenchPanel(panel), caudra: panel === "files" && caudraView, center: !isMobile || panel === "chat" }} />
    </Suspense>}
  </DocsLinks.Provider>
}
