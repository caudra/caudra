import { useEffect, type ComponentProps } from "react"

import {
  Sidebar,
  SidebarContent,
  SidebarFooter,
  SidebarHeader,
} from "@/components/ui/sidebar"
import { DevicesPanel } from "@/devices/devices-panel"
import { serverVersion } from "@/lib/server-status"
import { NodesPanel } from "@/nodes/nodes-panel"
import { ProjectTree } from "@/projects/project-tree"
import { SearchBox, SessionList } from "@/sessions/session-list"
import { linkedMachines, useApp } from "@/store"

/** Lists the sessions and projects again once the server is reachable,
 * once the chat reconnects, and when the page comes back into focus, so a
 * session a terminal let go of, or a worktree it made, shows; the nodes
 * once the server is reachable, which the status stream then keeps
 * current; the projects when a machine links; and the sessions when one
 * opens that the list does not hold. */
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
  const refreshSessions = useApp((state) => state.refreshSessions)
  const refreshProjects = useApp((state) => state.refreshProjects)
  const refreshNodes = useApp((state) => state.refreshNodes)
  const linked = useApp((state) => linkedMachines(state).map((node) => node.id).join(" "))
  useEffect(() => {
    if (online) {
      void refreshNodes()
    }
  }, [online, refreshNodes])
  useEffect(() => {
    if (online) {
      void refreshSessions()
      void refreshProjects()
    }
  }, [online, chatOpen, refreshSessions, refreshProjects])
  useEffect(() => {
    if (online && linked !== "") {
      void refreshProjects()
    }
  }, [linked])
  // Only opening a session asks: a list that finds the open session on a
  // later page, or loses it to a refresh, must not list again from the top.
  useEffect(() => {
    if (online && unlisted) {
      void refreshSessions()
    }
  }, [activeSessionId])
  useEffect(() => {
    if (!online) {
      return
    }
    const refreshed = () => {
      void refreshSessions()
      void refreshProjects()
    }
    window.addEventListener("focus", refreshed)
    return () => window.removeEventListener("focus", refreshed)
  }, [online, refreshSessions, refreshProjects])
}

export function AppSidebar(props: ComponentProps<typeof Sidebar>) {
  const version = useApp(serverVersion)
  const online = useApp((state) => state.connection === "online")
  useListedSessions()
  return (
    <Sidebar {...props}>
      <SidebarHeader className="gap-2 px-3 py-3">
        <span className="px-1 text-sm font-semibold">Caudra</span>
        <SearchBox />
      </SidebarHeader>
      <SidebarContent>
        <ProjectTree />
        <SessionList />
      </SidebarContent>
      <SidebarFooter className="gap-1 px-2 py-3">
        {online && <DevicesPanel />}
        {online && <NodesPanel />}
        <span className="px-2 text-xs text-muted-foreground" data-testid="server-version">
          {version}
        </span>
      </SidebarFooter>
    </Sidebar>
  )
}
