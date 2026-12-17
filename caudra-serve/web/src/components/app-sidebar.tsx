import { useEffect, useRef, useState, type ComponentProps } from "react"
import { cn } from "cn"
import { XIcon } from "lucide-react"

import { AppsLauncher } from "#web/apps/apps-list"
import { Brand } from "#web/components/brand"
import { Button } from "#web/components/ui/button"
import { SidebarAttention } from "#web/attention/sidebar"
import { SettingsMenu } from "#web/components/settings-menu"
import { NewSessionButton, SearchEverythingButton, SidebarToggle } from "#web/components/shell"
import { HoverCardsContext, useHoverCards } from "#web/hooks/use-hover-cards"
import {
  Sidebar,
  SidebarContent,
  SidebarFooter,
  SidebarHeader,
  useSidebar,
} from "#web/components/ui/sidebar"
import { PickedContext } from "#web/projects/jump"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "#web/components/ui/tabs"
import { PROJECTS_LABEL, ProjectTree, ScopePickedContext } from "#web/projects/project-tree"
import { Overview, Scope } from "#web/projects/scope"
import { SearchBox, SessionList } from "#web/sessions/session-list"
import { SessionRail } from "#web/sessions/session-rail"
import { revealRow } from "#web/sessions/session-row"
import { nodeOf } from "@/lib/node"
import { projectsOf, useApp } from "@/store"

const PROJECTS = "projects"
const SESSIONS = "sessions"

/** Lists the nodes once the server is reachable, which the event stream
 * then keeps current, as it does the sessions and every machine's
 * projects; and the sessions when one opens that the list does not hold. */
function useListedSessions() {
  const online = useApp((state) => state.connection === "online")
  const activeSessionId = useApp((state) => state.activeSessionId)
  const unlisted = useApp(
    (state) =>
      state.activeSessionId !== null &&
      state.listed !== null &&
      !state.listed.some((session) => session.id === state.activeSessionId)
  )
  const refreshSessions = useApp((state) => state.refreshSessions)
  const refreshNodes = useApp((state) => state.refreshNodes)
  useEffect(() => {
    if (online) {
      void refreshNodes()
    }
  }, [online, refreshNodes])
  // Only opening a session asks: a list that finds the open session on a
  // later page, or loses it to a refresh, must not list again from the top.
  useEffect(() => {
    if (online && unlisted) {
      void refreshSessions()
    }
  }, [activeSessionId])
}

function Projects({ active }: { active: boolean }) {
  const { setOpenMobile } = useSidebar()
  const nav = useRef<HTMLElement>(null)
  const group = useApp(state => state.group)
  const listed = useApp(state => projectsOf(state, nodeOf(state.group)) !== null)
  useEffect(() => {
    if (!active) return
    const current = nav.current?.querySelector('[aria-current="true"], [aria-current="location"]')
    if (current) revealRow(current)
  }, [group, listed, active])
  return (
    <nav ref={nav} aria-label="Projects and worktrees" className="project-nav h-full overflow-x-hidden overflow-y-auto" data-testid="scope-projects">
      <PickedContext.Provider value={() => setOpenMobile(false)}>
        <ProjectTree />
      </PickedContext.Provider>
    </nav>
  )
}

export function AppSidebar(props: ComponentProps<typeof Sidebar>) {
  const { open, setOpen, isMobile, setOpenMobile } = useSidebar()
  const header = useRef<HTMLDivElement>(null)
  const sessionsTab = useRef<HTMLButtonElement>(null)
  const [view, setView] = useState(SESSIONS)
  const railed = !open && !isMobile
  const browsing = !railed && view === PROJECTS
  const showSessions = () => {
    setView(SESSIONS)
    sessionsTab.current?.focus({ preventScroll: true })
  }
  const tip = railed ? "right" : "bottom"
  const hover = useHoverCards()
  useListedSessions()
  return (
    <Sidebar {...props}>
      <SidebarHeader className="gap-0 p-0">
        {isMobile && (
          <div className="flex shrink-0 items-center justify-between px-3 pt-2">
            <Brand />
            <Button variant="ghost" size="icon" aria-label="Close sidebar" onPointerDown={(event) => event.stopPropagation()} onClick={() => setOpenMobile(false)}><XIcon /></Button>
          </div>
        )}
        {!isMobile && (
          <div ref={header} className={cn("flex items-center gap-1", railed ? "flex-col pt-1" : "h-9 px-2.5")} data-testid="sidebar-buttons">
            <SidebarToggle tip={tip} />
            <Brand className={railed ? "sr-only" : "mr-auto"} />
            <SearchEverythingButton tip={tip} />
            <NewSessionButton tip={tip} />
          </div>
        )}
      </SidebarHeader>
      <div className={railed ? "mx-2 flex flex-col items-center gap-1 border-t pt-1" : "shrink-0"}>
        <Scope rail={railed} expand={() => {
          setView(PROJECTS)
          setOpen(true)
          header.current?.querySelector<HTMLButtonElement>('[data-sidebar="trigger"]')?.focus()
        }} />
      </div>
      <SidebarAttention rail={railed} />
      <Tabs value={browsing ? PROJECTS : SESSIONS} onValueChange={setView} className="min-h-0 flex-1 flex-col gap-1">
        {!railed && (
          <TabsList aria-label="Sidebar view" className="mx-2 w-auto shrink-0 pointer-coarse:min-h-12">
            <TabsTrigger value={PROJECTS} data-testid="sidebar-projects">{PROJECTS_LABEL}</TabsTrigger>
            <TabsTrigger ref={sessionsTab} value={SESSIONS} data-testid="sidebar-sessions">Sessions</TabsTrigger>
          </TabsList>
        )}
        {!railed && (
          <TabsContent value={PROJECTS} forceMount hidden={!browsing} className="min-h-0">
            <ScopePickedContext.Provider value={showSessions}>
              <Projects active={browsing} />
            </ScopePickedContext.Provider>
          </TabsContent>
        )}
        <TabsContent value={SESSIONS} forceMount hidden={browsing} className="flex min-h-0 flex-col hidden:hidden" tabIndex={-1}>
          <div className={cn("shrink-0 px-2 py-1", railed && "hidden")}><SearchBox /></div>
          <HoverCardsContext.Provider value={hover.cards}>
            <div className="relative flex min-h-0 flex-1 flex-col" {...hover.list}>
              <SidebarContent className={cn("session-nav", railed && "invisible")}>
                <SessionList />
              </SidebarContent>
              {railed && <SessionRail />}
            </div>
          </HoverCardsContext.Provider>
        </TabsContent>
      </Tabs>
      <SidebarFooter className={railed ? "items-center px-0 py-1" : "flex-row items-center gap-1 border-t p-0 pr-2"}>
        <SettingsMenu iconOnly={railed} />
        {!railed && <><Overview /><AppsLauncher /></>}
      </SidebarFooter>
    </Sidebar>
  )
}
