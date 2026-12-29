import { Activity, Fragment, lazy, Suspense, useEffect, useMemo, useRef, useState } from "react"
import { createPortal } from "react-dom"
import { useRouter } from "@tanstack/react-router"
import { useShallow } from "zustand/react/shallow"
import { useDefaultLayout } from "react-resizable-panels"

import { BrowserDiscovery } from "#web/browser/discovery"
import type { BrowserTab } from "#web/browser/page"
import { CloseTabsDialog } from "#web/center/close-tabs"
import { CenterContext, useCenter, type TabBarEdges } from "#web/center/context"
import { activeTab, groupOf, isIncognitoTab, type CenterTab, type ChatTab, type LayoutNode, type TabId } from "@/center/model"
import { TabGroupView } from "#web/center/tab-group"
import { useTurnEndRefresh } from "@/changes/turn-end-refresh"
import { ChatPane, UNTITLED_SESSION } from "#web/chat/chat-pane"
import { lastPrompt } from "@/chat/turns"
import { MainPane, NewChat } from "#web/components/main-pane"
import { Region } from "#web/components/region"
import { ResizableHandle, ResizablePanel, ResizablePanelGroup } from "#web/components/ui/resizable"
import { useIncognito } from "@/incognito"
import { useIntelKeys } from "#web/intel/keys"
import { nodeOf } from "@/lib/node"
import { isSignedIn } from "#web/lib/server-status"
import { followFocusedChat, useOnFleetPage } from "#web/router"
import { RenameSessionDialog } from "#web/sessions/rename-dialog"
import { linkedMachines, servesTerminals, useApp } from "@/store"

const Home = lazy(() => import("#web/home/home"))
const IntelSurfaces = lazy(() => import("#web/intel/surfaces"))
const TerminalView = lazy(() => import("#web/terminal/terminal-view").then((module) => ({ default: module.TerminalView })))
const BrowserPage = lazy(() => import("#web/browser/page"))
const DesktopView = lazy(() => import("#web/computers/desktop-view").then((module) => ({ default: module.DesktopView })))
const FileTab = lazy(() => import("#web/workbench/file-tab"))
const UntitledTab = lazy(() => import("#web/workbench/untitled-tab"))
const LanguagePicker = lazy(() => import("#web/workbench/language-picker"))
const SaveAsDialog = lazy(() => import("#web/workbench/save-as-dialog"))
const CreateFileDialog = lazy(() => import("#web/workbench/create-file-dialog"))
const CompareRevisionPicker = lazy(() => import("#web/workbench/compare-revision-picker"))
const DiffTab = lazy(() => import("#web/workbench/diff-tab"))
const GraphTab = lazy(() => import("#web/workbench/source-control/graph-tab"))
const BoardTab = lazy(() => import("#web/board/board-tab"))
const CommitTab = lazy(() => import("#web/workbench/source-control/commit-tab"))
const MergeTab = lazy(() => import("#web/merge/merge-tab"))
const MergePreviewTab = lazy(() => import("#web/merge/merge-tab").then((module) => ({ default: module.MergePreviewTab })))
const CompareTab = lazy(() => import("#web/workbench/source-control/compare-tab"))
const ChangeRequestTab = lazy(() => import("#web/integrations/change-requests/tab"))
const PullRequestsTab = lazy(() => import("#web/integrations/change-requests/search-tab"))
const IncognitoTab = lazy(() => import("#web/incognito/incognito-tab"))
const AppView = lazy(() => import("#web/apps/app-view").then((module) => ({ default: module.AppView })))
const HOST_CLASS = "flex min-h-0 min-w-0 flex-1 flex-col"
const MIN_PANE = "160px"
const LOADING = "p-6 text-sm text-muted-foreground"

function LayoutView({ node }: { node: LayoutNode }) {
  const resize = useApp((state) => state.resizeCenterSplit)
  if (node.kind === "group") return <TabGroupView group={node.id} />
  const ids = node.children.map((child) => child.id)
  return (
    <ResizablePanelGroup
      key={ids.join(" ")}
      id={node.id}
      orientation={node.orientation}
      defaultLayout={Object.fromEntries(ids.map((id, index) => [id, node.sizes[index]!]))}
      onLayoutChanged={(layout, meta) => {
        if (meta.isUserInteraction) resize(node.id, ids.map((id) => layout[id] ?? 0))
      }}
    >
      {node.children.map((child, index) => (
        <Fragment key={child.id}>
          {index > 0 && <ResizableHandle aria-label="Resize pane" />}
          <ResizablePanel id={child.id} minSize={MIN_PANE} className="flex min-h-0 min-w-0 flex-col">
            <LayoutView node={child} />
          </ResizablePanel>
        </Fragment>
      ))}
    </ResizablePanelGroup>
  )
}

/** Whether `id` is the tab its pane shows, and whether that pane has the
 * keyboard. On a narrow screen only the one shown tab is either. */
function useTabShown(id: TabId): { shown: boolean; focused: boolean } {
  const { flat } = useCenter()
  return useApp(
    useShallow((state) => {
      if (flat) {
        const shown = activeTab(state.center) === id
        return { shown, focused: shown }
      }
      const group = groupOf(state.center, id)
      const shown = group !== undefined && state.center.groups[group]!.active === id
      return { shown, focused: shown && state.center.activeGroup === group }
    })
  )
}

function TerminalContent({ tab, focused }: { tab: Extract<CenterTab, { kind: "terminal" }>; focused: boolean }) {
  const signedIn = useApp(isSignedIn)
  const listed = useApp((state) => state.terminals.some((terminal) => terminal.id === tab.id && nodeOf(terminal) === tab.node))
  if (!signedIn) return <p className={LOADING}>Sign in to open a terminal.</p>
  if (!listed) return <p className={LOADING}>Connecting to the terminal…</p>
  return (
    <Suspense fallback={<p className={LOADING}>Loading terminal…</p>}>
      <TerminalView id={tab.id} node={tab.node} shown={focused} />
    </Suspense>
  )
}

function ChatTabServices({ sessionId }: { sessionId: string }) {
  const session = useApp(useShallow((state) => {
    const session = state.sessions[sessionId]
    if (!session) return null
    const { id, cwd, title, node, turns, turn } = session
    return { id, cwd: cwd ?? "", title, node, name: title || UNTITLED_SESSION, prompt: lastPrompt(turns), running: turn !== null }
  }))
  useTurnEndRefresh(sessionId, session?.prompt ?? null, session?.running ?? false)
  return session && <RenameSessionDialog session={session} />
}

/** A chat tab's session, loaded once its tab shows when the address does
 * not name it. */
function ChatContent({ tab, shown }: { tab: ChatTab; shown: boolean }) {
  const online = useApp((state) => state.connection === "online")
  const loaded = useApp((state) => state.sessions[tab.session] !== undefined)
  const openInBackground = useApp((state) => state.openInBackground)
  useEffect(() => {
    if (shown && online && !loaded) openInBackground({ id: tab.session, cwd: null, title: null, node: tab.node })
  }, [shown, online, loaded, tab, openInBackground])
  return (
    <MainPane>
      <ChatTabServices sessionId={tab.session} />
      <Activity mode={shown ? "visible" : "hidden"}>
        <ChatPane sessionId={tab.session} />
      </Activity>
    </MainPane>
  )
}

/** An app's UI from the first time its tab shows. Hidden again, it keeps its frame, so switching
 * tabs neither reloads the app nor mints another frame. */
function AppContent({ app, shown }: { app: string; shown: boolean }) {
  const [seen, setSeen] = useState(shown)
  if (shown && !seen) setSeen(true)
  if (!seen) return null
  return (
    <Suspense fallback={<p className={LOADING}>Loading app…</p>}>
      <AppView app={app} shown={shown} />
    </Suspense>
  )
}

function BrowserContent({ id, tab }: { id: TabId; tab: BrowserTab }) {
  const signedIn = useApp(isSignedIn)
  if (!signedIn) return <p className={LOADING}>Sign in to open the browser.</p>
  return (
    <Suspense fallback={<p className={LOADING}>Loading browser…</p>}>
      <BrowserPage id={id} tab={tab} />
    </Suspense>
  )
}

/** A tab's content. A browser page or a desktop streams only while its pane shows it,
 * except a new one, which stays until the page it asked for exists. A file's
 * editor stays, so its undo history does, as a merge editor's does, and a diff
 * loads when shown. A hidden board, graph, commit or compare keeps its state but runs no
 * effects, so it neither polls nor follows the store until shown again. */
function TabContent({ id }: { id: TabId }) {
  const tab = useApp((state) => state.center.tabs[id])
  const { shown, focused } = useTabShown(id)
  const activity = shown ? "visible" : "hidden"
  const launched = useApp((state) => state.launchedSession)
  const card = useApp((state) => state.cardLaunches[id])
  if (tab === undefined) return null
  switch (tab.kind) {
    case "home":
      return (
        <MainPane>
          <Suspense fallback={<p className={LOADING}>Loading Home…</p>}>
            <Home id={id} shown={shown} />
          </Suspense>
        </MainPane>
      )
    case "chat":
      return <ChatContent tab={tab} shown={shown} />
    case "chat-new":
      return (
        <MainPane>
          <NewChat placement={{ bind: id }} node={tab.node} cwd={tab.cwd} prompt={tab.prompt} card={card} complete={(session) => launched(id, session)} />
        </MainPane>
      )
    case "incognito":
      return (
        <MainPane>
          <Suspense fallback={<p className={LOADING}>Loading incognito chat…</p>}>
            <IncognitoTab id={id} tab={tab} focused={focused} />
          </Suspense>
        </MainPane>
      )
    case "change-request":
      return <Suspense fallback={<p className={LOADING}>Loading change request…</p>}><ChangeRequestTab id={id} tab={tab} shown={shown} /></Suspense>
    case "pull-requests":
      return <Suspense fallback={<p className={LOADING}>Loading change requests…</p>}><PullRequestsTab tab={tab} shown={shown} /></Suspense>
    case "app":
      return <AppContent app={tab.app} shown={shown} />
    case "terminal":
      return <TerminalContent tab={tab} focused={focused} />
    case "computer":
      return shown ? (
        <MainPane>
          <Suspense fallback={<p className={LOADING}>Loading desktop…</p>}>
            <DesktopView node={tab.node} name={tab.name} />
          </Suspense>
        </MainPane>
      ) : null
    case "browser":
      return shown ? <BrowserContent id={id} tab={tab} /> : null
    case "browser-new":
      return <BrowserContent id={id} tab={tab} />
    case "file":
      return (
        <Suspense fallback={<p className={LOADING}>Loading editor…</p>}>
          <FileTab id={id} tab={tab} shown={shown} focused={focused} />
        </Suspense>
      )
    case "untitled":
      return (
        <Suspense fallback={<p className={LOADING}>Loading editor…</p>}>
          <UntitledTab id={id} tab={tab} focused={focused} />
        </Suspense>
      )
    case "diff":
      return shown ? (
        <Suspense fallback={<p className={LOADING}>Loading diff…</p>}>
          <DiffTab id={id} tab={tab} />
        </Suspense>
      ) : null
    case "graph":
      return (
        <Activity mode={activity}>
          <Suspense fallback={<p className={LOADING}>Loading graph…</p>}>
            <GraphTab id={id} tab={tab} />
          </Suspense>
        </Activity>
      )
    case "board":
      return (
        <Activity mode={activity}>
          <Suspense fallback={<p className={LOADING}>Loading board…</p>}>
            <BoardTab id={id} tab={tab} />
          </Suspense>
        </Activity>
      )
    case "commit":
      return (
        <Activity mode={activity}>
          <Suspense fallback={<p className={LOADING}>Loading commit…</p>}>
            <CommitTab id={id} tab={tab} shown={shown} focused={focused} />
          </Suspense>
        </Activity>
      )
    case "merge":
      return (
        <Suspense fallback={<p className={LOADING}>Loading merge editor…</p>}>
          <MergeTab id={id} tab={tab} shown={shown} focused={focused} />
        </Suspense>
      )
    case "merge-preview":
      return (
        <Suspense fallback={<p className={LOADING}>Loading merge preview…</p>}>
          <MergePreviewTab id={id} tab={tab} focused={focused} />
        </Suspense>
      )
    case "compare":
      return (
        <Activity mode={activity}>
          <Suspense fallback={<p className={LOADING}>Loading comparison…</p>}>
            <CompareTab id={id} tab={tab} />
          </Suspense>
        </Activity>
      )
  }
}

/** A tab whose content fails alone, and tries again once the tab shows again. */
function TabRegion({ id }: { id: TabId }) {
  const { shown } = useTabShown(id)
  return <Region part="This tab" resetKey={shown}><TabContent id={id} /></Region>
}

/** Keeps the address on the session of the chat focused last, once no fleet page shows. The address
 * a page loads with wins over the chat this browser last focused. */
function useChatRoute() {
  const router = useRouter()
  const focused = useApp(({ center }) => center.chat === null ? undefined : center.tabs[center.chat])
  const session = focused?.kind === "chat" ? focused.session : null
  const node = focused?.kind === "chat" ? focused.node : undefined
  const fleet = useOnFleetPage()
  const loaded = useRef(false)
  useEffect(() => {
    if (followFocusedChat(router, localStorage, session, !loaded.current, node)) loaded.current = true
  }, [session, node, fleet])
}

function useIncognitoReaper() {
  const open = useIncognito(useShallow((chats) => Object.keys(chats)))
  const shown = useApp(useShallow((state) => Object.values(state.center.tabs).filter(isIncognitoTab).map((tab) => tab.id)))
  const reconcile = useApp((state) => state.reconcileCenterTabs)
  useEffect(() => {
    if (shown.some((id) => !open.includes(id))) reconcile((tab) => isIncognitoTab(tab) && !open.includes(tab.id), [])
  }, [open, shown, reconcile])
}

/** The elements each tab's content portals into, one per tab, kept while the tab stays open. */
function portalHosts() {
  const hosts = new Map<TabId, HTMLElement>()
  return {
    host: (id: TabId) => {
      let element = hosts.get(id)
      if (element === undefined) {
        element = document.createElement("div")
        element.className = HOST_CLASS
        hosts.set(id, element)
      }
      return element
    },
    keep: (ids: TabId[]) => {
      for (const [id, element] of hosts) {
        if (ids.includes(id)) continue
        element.remove()
        hosts.delete(id)
      }
    },
  }
}
/** The tabs beside the chat: terminals, browser pages and chats,
 * in panes split and sized as this browser last left them. On a narrow
 * screen, `flat` shows every pane's tabs in one. */
export function CenterArea({ flat = false, edges }: { flat?: boolean; edges?: TabBarEdges }) {
  const intelPanel = useApp(state => state.intelPanel)
  const intelLayout = useDefaultLayout({ id: "caudra-intel-drawer" })
  useIntelKeys()
  const online = useApp((state) => state.connection === "online")
  const root = useApp((state) => state.center.root)
  const ids = useApp(useShallow((state) => Object.keys(state.center.tabs)))
  const error = useApp((state) => state.terminalError)
  const choosingLanguage = useApp((state) => state.choosingLanguage)
  const savingAs = useApp((state) => state.savingAs)
  const creatingFile = useApp((state) => state.creatingFile)
  const comparingRevision = useApp((state) => state.comparingRevision)
  const refreshTerminals = useApp((state) => state.refreshTerminals)
  const serving = useApp((state) =>
    linkedMachines(state)
      .filter(servesTerminals)
      .map((machine) => machine.id)
      .join(" ")
  )
  const [{ host, keep }] = useState(portalHosts)
  const context = useMemo(() => ({ flat, host, edges }), [flat, host, edges])
  useEffect(() => {
    if (online) void refreshTerminals()
  }, [online, refreshTerminals, serving])
  useEffect(() => keep(ids), [keep, ids])
  useChatRoute()
  useIncognitoReaper()
  return (
    <CenterContext.Provider value={context}>
      <BrowserDiscovery />
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        {error && (
          <p role="status" className="border-b px-4 py-1 text-xs text-muted-foreground" data-testid="terminal-status">
            {error}
          </p>
        )}
        {flat ? <TabGroupView group={null} /> : <ResizablePanelGroup orientation="vertical" defaultLayout={intelLayout.defaultLayout} onLayoutChanged={(layout, meta) => { if (intelPanel) intelLayout.onLayoutChanged(layout, meta) }}>
          <ResizablePanel id="editors" minSize="160px" className="flex min-h-0 flex-col"><LayoutView node={root} /></ResizablePanel>
          {intelPanel && <>
            <ResizableHandle aria-label="Resize Problems and editor" />
            <ResizablePanel id="intel" defaultSize="35%" minSize="180px" className="flex min-h-0 flex-col"><Suspense fallback={null}><IntelSurfaces panel={intelPanel} phone={false} /></Suspense></ResizablePanel>
          </>}
        </ResizablePanelGroup>}
      </div>
      {flat && intelPanel && <Suspense fallback={null}><IntelSurfaces panel={intelPanel} phone /></Suspense>}
      {ids.map((id) => createPortal(<TabRegion id={id} />, host(id), id))}
      <CloseTabsDialog />
      {choosingLanguage !== null && (
        <Suspense fallback={null}>
          <LanguagePicker id={choosingLanguage} />
        </Suspense>
      )}
      {savingAs !== null && (
        <Suspense fallback={null}>
          <SaveAsDialog key={savingAs.id} saving={savingAs} />
        </Suspense>
      )}
      {creatingFile !== null && (
        <Suspense fallback={null}>
          <CreateFileDialog creating={creatingFile} />
        </Suspense>
      )}
      {comparingRevision !== null && (
        <Suspense fallback={null}>
          <CompareRevisionPicker target={comparingRevision} />
        </Suspense>
      )}
    </CenterContext.Provider>
  )
}
