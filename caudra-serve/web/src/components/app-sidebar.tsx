import { useEffect, type ComponentProps } from "react"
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
import { ScopePicker } from "#web/projects/scope-picker"
import { SearchBox, SessionList } from "#web/sessions/session-list"
import { SessionRail } from "#web/sessions/session-rail"
import { useApp } from "@/store"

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

/** The sessions, under the page's own buttons on a wide screen, where a phone has its top bar.
 * Collapsed there, it is a rail of those buttons, which stay where they were, the project picker
 * as a folder, and under them a mark for each session that needs the user, is pinned, works or
 * finished unseen. The list stays mounted behind the rail, so it comes back as it was. */
export function AppSidebar(props: ComponentProps<typeof Sidebar>) {
  const { open, isMobile, setOpenMobile } = useSidebar()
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
          <div className={cn("flex items-center gap-1", railed ? "flex-col pt-1" : "h-9 px-2.5")} data-testid="sidebar-buttons">
            <SidebarToggle tip={tip} />
            <Brand className={railed ? "sr-only" : "mr-auto"} />
            <SearchEverythingButton tip={tip} />
            <NewSessionButton tip={tip} />
          </div>
        )}
        <div className={cn("flex-col gap-2 px-3 pb-3", isMobile ? "pt-3" : "pt-1", railed ? "hidden" : "flex")}>
          <SearchBox />
          {!railed && <ScopePicker />}
        </div>
        {railed && (
          <div className="mx-2 flex justify-center border-t pt-1">
            <ScopePicker iconOnly />
          </div>
        )}
      </SidebarHeader>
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
