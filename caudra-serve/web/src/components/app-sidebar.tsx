import { useEffect } from "react"

import {
  Sidebar,
  SidebarContent,
  SidebarFooter,
  SidebarHeader,
} from "@/components/ui/sidebar"
import { serverVersion } from "@/lib/server-status"
import { ProjectList, SearchBox, SessionList } from "@/sessions/session-list"
import { useApp } from "@/store"

/** Lists the sessions again once the server is reachable, once the chat
 * reconnects, when a session opens that the list does not hold, and when
 * the page comes back into focus, so a session a terminal let go of shows. */
function useListedSessions() {
  const online = useApp((state) => state.connection === "online")
  const chatOpen = useApp((state) => state.chatConnection === "open")
  const activeSessionId = useApp((state) => state.activeSessionId)
  const unlisted = useApp(
    (state) =>
      state.activeSessionId !== null &&
      state.listed !== null &&
      !state.listed.some((session) => session.id === state.activeSessionId)
  )
  const refresh = useApp((state) => state.refreshSessions)
  useEffect(() => {
    if (online) {
      void refresh()
    }
  }, [online, chatOpen, refresh])
  // Only opening a session asks: a list that finds the open session on a
  // later page, or loses it to a refresh, must not list again from the top.
  useEffect(() => {
    if (online && unlisted) {
      void refresh()
    }
  }, [activeSessionId])
  useEffect(() => {
    if (!online) {
      return
    }
    const refreshed = () => void refresh()
    window.addEventListener("focus", refreshed)
    return () => window.removeEventListener("focus", refreshed)
  }, [online, refresh])
}

export function AppSidebar() {
  const version = useApp(serverVersion)
  useListedSessions()
  return (
    <Sidebar>
      <SidebarHeader className="gap-2 px-3 py-3">
        <span className="px-1 text-sm font-semibold">Caudra</span>
        <SearchBox />
      </SidebarHeader>
      <SidebarContent>
        <ProjectList />
        <SessionList />
      </SidebarContent>
      <SidebarFooter
        className="px-4 py-3 text-xs text-muted-foreground"
        data-testid="server-version"
      >
        {version}
      </SidebarFooter>
    </Sidebar>
  )
}
