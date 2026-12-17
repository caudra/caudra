import { useEffect, useRef, type ComponentProps } from "react"
import { cn } from "cn"
import { XIcon } from "lucide-react"

import { AppsList } from "#web/apps/apps-list"
import { Brand } from "#web/components/brand"
import { Button } from "#web/components/ui/button"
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
import { ProjectTree } from "#web/projects/project-tree"
import { Scope } from "#web/projects/scope"
import { SearchBox, SessionList } from "#web/sessions/session-list"
import { SessionRail } from "#web/sessions/session-rail"
import { revealRow } from "#web/sessions/session-row"
import { nodeOf } from "@/lib/node"
import { projectsOf, useApp } from "@/store"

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

function Projects({ rail }: { rail: boolean }) {
  const { setOpenMobile } = useSidebar()
  const nav = useRef<HTMLElement>(null)
  const group = useApp(state => state.group)
  const listed = useApp(state => projectsOf(state, nodeOf(state.group)) !== null)
  useEffect(() => {
    if (rail) return
    const current = nav.current?.querySelector('[aria-current="true"], [aria-current="location"]')
    if (current) revealRow(current)
  }, [group, listed, rail])
  return (
    <nav ref={nav} aria-label="Projects and worktrees" className={cn("project-nav max-h-[clamp(4rem,50%_-_6.5rem,40%)] min-h-0 overflow-x-hidden overflow-y-auto", rail && "hidden")} data-testid="scope-projects">
      <PickedContext.Provider value={() => setOpenMobile(false)}>
        <ProjectTree />
      </PickedContext.Provider>
    </nav>
  )
}

export function AppSidebar(props: ComponentProps<typeof Sidebar>) {
  const { open, setOpen, isMobile, setOpenMobile } = useSidebar()
  const header = useRef<HTMLDivElement>(null)
  const railed = !open && !isMobile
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
      <Projects rail={railed} />
      <div className={railed ? "mx-2 flex justify-center border-t pt-1" : "shrink-0"}>
        <Scope rail={railed} expand={() => {
          setOpen(true)
          header.current?.querySelector<HTMLButtonElement>('[data-sidebar="trigger"]')?.focus()
        }} />
      </div>
      <div className={cn("shrink-0 px-3 py-1", railed && "hidden")}>
        <SearchBox />
      </div>
      <HoverCardsContext.Provider value={hover.cards}>
        <div className="relative flex min-h-0 flex-1 flex-col" {...hover.list}>
          <SidebarContent className={cn(railed && "invisible")}>
            <SessionList />
          </SidebarContent>
          {railed && <SessionRail />}
        </div>
      </HoverCardsContext.Provider>
      <SidebarFooter className={railed ? "items-center px-0 py-1" : "border-t p-0"}>
        {!railed && <AppsList />}
        <SettingsMenu iconOnly={railed} />
      </SidebarFooter>
    </Sidebar>
  )
}
