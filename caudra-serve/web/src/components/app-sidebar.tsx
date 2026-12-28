import { useContext, useEffect, useId, useRef, useState, type ComponentProps } from "react"
import { cn } from "cn"
import { XIcon } from "lucide-react"

import { AppsLauncher } from "#web/apps/apps-list"
import { Brand } from "#web/components/brand"
import { Button } from "#web/components/ui/button"
import { OverviewButton } from "#web/attention/sidebar"
import { Region } from "#web/components/region"
import { SettingsMenu } from "#web/components/settings-menu"
import { NewSessionButton, SearchEverythingButton, SidebarToggle } from "#web/components/shell"
import { HoverCardsContext, useHoverCards } from "#web/hooks/use-hover-cards"
import {
  Sidebar,
  SidebarFooter,
  SidebarHeader,
  useSidebar,
} from "#web/components/ui/sidebar"
import { PickedContext } from "#web/projects/jump"
import { ProjectTree, ScopePickedContext } from "#web/projects/project-tree"
import { Overview, Scope } from "#web/projects/scope"
import { useAddress } from "#web/router"
import { NeedsYou, WorkingEverywhere } from "#web/sessions/across-spaces"
import { SearchBox, SelectionBar, SessionList, SidebarScroller } from "#web/sessions/session-list"
import { SessionRail } from "#web/sessions/session-rail"
import { revealRow } from "#web/sessions/session-row"
import { PageGroup } from "#web/spaces/page-group"
import { SpaceSwitcher } from "#web/spaces/switcher"
import { nodeOf } from "@/lib/node"
import { projectsOf, StoreContext, useApp } from "@/store"

/** Lists the nodes once the server is reachable, which the event stream
 * then keeps current, as it does the sessions and every machine's
 * projects; and the sessions when one opens that the list does not hold. */
function useListedSessions(online: boolean) {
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

/** Keeps the spaces and what is in them current, which the switcher, the rows and the pages name. */
export function useKeptSpaces(online: boolean) {
  const store = useContext(StoreContext)!
  const revision = useApp((state) => state.spaces?.revision)
  useEffect(() => (online ? store.getState().watchSpaces() : undefined), [store, online])
  useEffect(() => { if (online && revision !== undefined) void store.getState().refreshSpaceItems() }, [store, online, revision])
}

function Projects({ active, id }: { active: boolean; id: string }) {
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
    <nav id={id} ref={nav} hidden={!active} aria-label="Projects and worktrees" data-testid="scope-projects">
      <PickedContext.Provider value={() => setOpenMobile(false)}>
        <ProjectTree />
      </PickedContext.Provider>
    </nav>
  )
}

/** The sidebar, which fails alone and keeps the sessions and spaces that other pages show current when it does. */
export function AppSidebar(props: ComponentProps<typeof Sidebar>) {
  const { isMobile } = useSidebar()
  const address = useAddress()
  const online = useApp((state) => state.connection === "online")
  useListedSessions(online)
  useKeptSpaces(online)
  return <Region part="The sidebar" resetKey={address} className={isMobile ? "flex-none border-b" : "h-full bg-sidebar"}><SidebarContents {...props} /></Region>
}

function SidebarContents(props: ComponentProps<typeof Sidebar>) {
  const { open, setOpen, isMobile, setOpenMobile } = useSidebar()
  const switcher = useRef<HTMLButtonElement>(null)
  const projectsId = useId()
  const [projects, setProjects] = useState(false)
  const railed = !open && !isMobile
  const browsing = !railed && projects
  const showSessions = () => {
    setProjects(false)
    switcher.current?.focus({ preventScroll: true })
  }
  const showProjects = () => {
    if (railed) setOpen(true)
    setProjects(true)
  }
  const back = (event: KeyboardEvent) => {
    if (!browsing || event.defaultPrevented || !(event.target instanceof Element)) return
    event.preventDefault()
    if (!event.target.closest("form")) showSessions()
  }
  const tip = railed ? "right" : "bottom"
  const scope = <Scope rail={railed} switcher={switcher} projectsId={projectsId} browsing={browsing} toggle={browsing ? showSessions : showProjects} />
  const hover = useHoverCards()
  return (
    <Sidebar {...props} onEscapeKeyDown={back} onKeyDown={event => {
      if (event.key === "Escape" && event.currentTarget.contains(event.target as Node)) back(event.nativeEvent)
    }}>
      <SidebarHeader className="gap-0 p-0">
        {isMobile && (
          <div className="flex shrink-0 items-center justify-between px-3 pt-2">
            <Brand />
            <Button variant="ghost" size="icon" aria-label="Close sidebar" onPointerDown={(event) => event.stopPropagation()} onClick={() => setOpenMobile(false)}><XIcon /></Button>
          </div>
        )}
        {!isMobile && (
          <div className={cn("flex items-center gap-1", railed ? "flex-col pt-1" : "h-9 px-2.5 pointer-coarse:h-11")} data-testid="sidebar-buttons">
            <SidebarToggle tip={tip} />
            <Brand className={railed ? "sr-only" : "mr-auto"} />
            <SearchEverythingButton tip={tip} />
            <NewSessionButton tip={tip} />
          </div>
        )}
      </SidebarHeader>
      <div className={railed ? "flex justify-center py-1 empty:hidden" : "shrink-0 px-2 py-1 empty:hidden"}><SpaceSwitcher look={railed ? "rail" : "sidebar"} /></div>
      {railed && (
        <>
          <div className="flex justify-center empty:hidden"><OverviewButton /></div>
          <PageGroup rail />
          <div className="mx-2 flex flex-col items-center gap-1 border-t pt-1">{scope}</div>
        </>
      )}
      <HoverCardsContext.Provider value={hover.cards}>
        <div className="relative flex min-h-0 flex-1 flex-col" {...hover.list}>
          <SidebarScroller
            view={railed ? "rail" : browsing ? "projects" : "sessions"}
            className={cn("project-nav session-nav min-h-0 flex-1 overflow-x-hidden overflow-y-auto overscroll-contain [scrollbar-gutter:stable] md:pointer-fine:[scrollbar-width:thin]", railed && "invisible")}
            above={
              <>
                <NeedsYou />
                <WorkingEverywhere />
                {!railed && <PageGroup rail={false} />}
              </>
            }
            bar={!railed && (
              <>
                {scope}
                <div hidden={browsing} className="px-2 pb-1"><SearchBox /></div>
                <SelectionBar />
              </>
            )}
          >
            {!railed && (
              <ScopePickedContext.Provider value={showSessions}>
                <Projects id={projectsId} active={browsing} />
              </ScopePickedContext.Provider>
            )}
            <div hidden={browsing}><SessionList /></div>
          </SidebarScroller>
          {railed && <SessionRail />}
        </div>
      </HoverCardsContext.Provider>
      <SidebarFooter className={railed ? "items-center px-0 py-1" : "flex-row items-center gap-1 border-t p-0 pr-2"}>
        <SettingsMenu iconOnly={railed} />
        {!railed && <><Overview /><AppsLauncher /></>}
      </SidebarFooter>
    </Sidebar>
  )
}
