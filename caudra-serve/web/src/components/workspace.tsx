import { lazy, Suspense, useEffect, useEffectEvent, useRef, useState } from "react"
import { BookOpenIcon, FileIcon, GitBranchIcon, ListTreeIcon, MessageSquareIcon, PanelRightIcon, ViewIcon, XIcon } from "lucide-react"
import type { GroupImperativeHandle } from "react-resizable-panels"

import { CenterArea } from "@/center/center-area"
import { isWorktreeTab } from "@/center/model"
import { AppSidebar } from "@/components/app-sidebar"
import { Button } from "@/components/ui/button"
import { ResizableHandle, ResizablePanel, ResizablePanelGroup } from "@/components/ui/resizable"
import { useSidebar } from "@/components/ui/sidebar"
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip"
import { HelpButton, isHelpTopic } from "@/docs/help-button"
import { DocsLinks } from "@/docs/links"
import { useDocsNavigation } from "@/docs/navigation"
import { isEdgeSwipe, type Point } from "@/lib/edge-swipe"
import { PANEL_IDS, readLayout, saveLayout, type PanelSelection } from "@/lib/layout"
import { undoToast } from "@/lib/toast"
import { usePanel } from "@/router"
import { useApp } from "@/store"
import { fileLocation } from "@/workbench/model"
import { useWorktree, worktreeRefOf } from "@/workbench/use-worktree"

const WorkbenchPanel = lazy(() => import("@/workbench/panel"))
const WorkbenchHosts = lazy(() => import("@/workbench/hosts"))
const PreviewPanel = lazy(() => import("@/media/preview-panel"))
const OrchestrationPanel = lazy(() => import("@/orchestration/panel"))
const DocsPanel = lazy(() => import("@/docs/panel"))
export const PANELS = {
  chat: { label: "Chat", icon: MessageSquareIcon },
  files: { label: "Files", icon: FileIcon },
  changes: { label: "Changes", icon: GitBranchIcon },
  preview: { label: "Preview", icon: ViewIcon },
  tasks: { label: "Tasks", icon: ListTreeIcon },
  docs: { label: "Docs", icon: BookOpenIcon },
} as const
const PHONE_PANELS: PanelSelection[] = ["chat", "files", "changes", "tasks"]
const OPEN_DIALOG = '[role="dialog"], [role="alertdialog"]'

export function PanelToggle() {
  const { panel, setPanel } = usePanel()
  return <Button variant="ghost" size="icon-sm" className="max-lg:hidden" aria-label={panel === "chat" ? "Open right panel" : "Close right panel"}
    onClick={() => setPanel(panel === "chat" ? "files" : "chat")}><PanelRightIcon /></Button>
}

function PanelNavigation({ phone = false }: { phone?: boolean }) {
  const { panel, setPanel } = usePanel()
  const ids = phone ? PHONE_PANELS : PANEL_IDS
  return <nav aria-label={phone ? "Workspace" : "Right panel"} className={phone ? "bottom-bar flex shrink-0 border-t bg-background" : "flex min-w-0 flex-1 overflow-x-auto"}>
    {ids.map((id) => <PanelTab key={id} id={id} phone={phone} current={panel === id} select={() => setPanel(id)} />)}
  </nav>
}

/** A desktop tab drops its icon, then its label, as the panel narrows, and
 * names itself in a tooltip while its label is hidden. */
function PanelTab({ id, phone, current, select }: { id: PanelSelection; phone: boolean; current: boolean; select: () => void }) {
  const { icon: Icon, label } = PANELS[id]
  const text = useRef<HTMLSpanElement>(null)
  const [tip, setTip] = useState(false)
  const tab = <button aria-label={phone ? undefined : label} aria-current={current ? "page" : undefined} onClick={select}
    className={`flex min-h-11 min-w-11 items-center justify-center gap-1 px-2 text-xs hover:bg-accent focus-visible:outline-2 focus-visible:outline-ring ${phone ? "flex-1 flex-col py-2" : "shrink-0 border-b-2"} ${current ? "border-primary bg-accent font-medium text-foreground" : "border-transparent text-muted-foreground"}`}>
    <Icon className={phone ? "size-4" : "size-4 @min-[25rem]:@max-[33rem]:hidden"} /><span ref={text} className={phone ? undefined : "@max-[25rem]:hidden"}>{label}</span>
  </button>
  if (phone) return tab
  return <Tooltip open={tip} onOpenChange={(open) => setTip(open && text.current?.offsetParent === null)}>
    <TooltipTrigger asChild>{tab}</TooltipTrigger>
    <TooltipContent>{label}</TooltipContent>
  </Tooltip>
}

function RightPanel({ phone = false, workbenchLoaded }: { phone?: boolean; workbenchLoaded: boolean }) {
  const { panel, setPanel } = usePanel()
  const close = () => {
    setPanel("chat")
    undoToast("Panel closed", () => setPanel(panel))
  }
  return <section aria-label="Workspace panel" className="flex h-full min-h-0 min-w-0 flex-col">
    <div className="@container flex shrink-0 border-b">
      {phone ? <h2 className="flex min-w-0 flex-1 items-center px-3 text-sm font-medium">{PANELS[panel].label}</h2> : <PanelNavigation />}
      {isHelpTopic(panel) && <HelpButton topic={panel} label={PANELS[panel].label} className="min-h-11 min-w-11 rounded-none" />}
      <Button className="min-h-11 min-w-11 rounded-none" variant="ghost" size="icon-sm" aria-label="Close panel" onClick={close}><XIcon /></Button>
    </div>
    {workbenchLoaded && <div className={isWorkbenchPanel(panel) ? "flex min-h-0 flex-1 flex-col" : "hidden"}>
      <Suspense fallback={<p className="p-6 text-sm text-muted-foreground">Loading workbench…</p>}><WorkbenchPanel /></Suspense>
    </div>}
    {panel === "preview" && <Suspense fallback={<p className="p-6 text-sm text-muted-foreground">Loading preview…</p>}><PreviewPanel /></Suspense>}
    {panel === "tasks" && <Suspense fallback={<p className="p-6 text-sm text-muted-foreground">Loading tasks…</p>}><OrchestrationPanel /></Suspense>}
    {panel === "docs" && <Suspense fallback={<p className="p-6 text-sm text-muted-foreground">Loading docs…</p>}><DocsPanel /></Suspense>}
  </section>
}

function DesktopWorkspace({ workbenchLoaded }: { workbenchLoaded: boolean }) {
  const { open, setOpen } = useSidebar()
  const { panel, setPanel, sessionId } = usePanel()
  const group = useRef<GroupImperativeHandle>(null)
  const rightOpen = panel !== "chat"
  useEffect(() => {
    const saved = readLayout(localStorage, sessionId)
    const sidebar = open ? saved.sidebar : 0
    const right = rightOpen ? saved.right : 0
    group.current?.setLayout({ sidebar, chat: 100 - sidebar - right, right })
  }, [sessionId, open, rightOpen])
  return <ResizablePanelGroup groupRef={group} orientation="horizontal" onLayoutChanged={(layout, meta) => {
    if (!meta.isUserInteraction) return
    const sizes = meta.requestedLayout ?? layout
    saveLayout(localStorage, sessionId, {
      ...(sizes.right > 0 ? { right: sizes.right } : {}),
      ...(sizes.sidebar > 0 ? { sidebar: sizes.sidebar } : {}),
    })
    if (layout.sidebar === 0 && open) setOpen(false)
    if (layout.right === 0 && rightOpen) setPanel("chat")
  }}>
    <ResizablePanel id="sidebar" defaultSize="20%" minSize="180px" maxSize="35%" collapsible inert={!open}>
      <AppSidebar collapsible="none" className="w-full" />
    </ResizablePanel>
    <ResizableHandle aria-label="Resize sidebar" disabled={!open} />
    <ResizablePanel id="chat" data-testid="chat-panel" minSize="300px" defaultSize="45%" className="flex min-h-0 flex-col"><CenterArea /></ResizablePanel>
    <ResizableHandle aria-label="Resize right panel" disabled={!rightOpen} />
    <ResizablePanel id="right" defaultSize="35%" minSize="240px" maxSize="65%" collapsible inert={!rightOpen}><RightPanel workbenchLoaded={workbenchLoaded} /></ResizablePanel>
  </ResizablePanelGroup>
}

function useSwipeBack(enabled: boolean, back: () => void) {
  const latest = useRef(back)
  latest.current = back
  useEffect(() => {
    if (!enabled) return
    let start: Point | null = null
    const down = (event: TouchEvent) => {
      const touch = event.touches.length === 1 ? event.touches[0] : null
      start = touch && !document.querySelector(OPEN_DIALOG) ? { x: touch.clientX, y: touch.clientY } : null
    }
    const up = (event: TouchEvent) => {
      const touch = event.changedTouches[0]
      if (start && isEdgeSwipe(start, { x: touch.clientX, y: touch.clientY })) latest.current()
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
 * worktree, then drops it from the address. A phone shows the tab. */
function useFileLinks(phone: boolean) {
  const { search, panel, setPanel } = usePanel()
  const worktree = useWorktree()
  const openFile = useApp((state) => state.openFile)
  const openDiff = useApp((state) => state.openDiff)
  const follow = useEffectEvent(() => {
    if (worktree === null || (search.file === undefined && search.diff === undefined)) return
    const ref = worktreeRefOf(worktree)
    if (search.file !== undefined) {
      const { path, line } = fileLocation(search.file)
      openFile(ref, path, { line })
    }
    if (search.diff !== undefined) openDiff(ref, search.diff, search.staged ? "staged" : "working")
    setPanel(phone ? "chat" : panel, { file: undefined, diff: undefined, staged: undefined })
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
  useFileLinks(isMobile)
  useEffect(() => { saveLayout(localStorage, sessionId, { panel }) }, [sessionId, panel])
  useEffect(() => { if (sessionId !== null) setOpenMobile(false) }, [sessionId, setOpenMobile])
  useSwipeBack(isMobile, () => panel === "chat" ? setOpenMobile(true) : setPanel("chat"))
  const { open } = useDocsNavigation()
  return <DocsLinks.Provider value={open}>
    {isMobile ? <>
      <AppSidebar />
      <div className={panel === "chat" ? "flex min-h-0 flex-1 flex-col" : "hidden"}><CenterArea flat /></div>
      <div className={panel !== "chat" ? "min-h-0 flex-1" : "hidden"}><RightPanel phone workbenchLoaded={workbenchVisited} /></div>
      <PanelNavigation phone />
    </> : <div className="min-h-0 flex-1"><DesktopWorkspace workbenchLoaded={workbenchVisited} /></div>}
    {(workbenchVisited || tabbed) && <Suspense fallback={null}>
      <WorkbenchHosts withCurrent={workbenchVisited} surfaces={{ panel: isWorkbenchPanel(panel), center: !isMobile || panel === "chat" }} />
    </Suspense>}
  </DocsLinks.Provider>
}
