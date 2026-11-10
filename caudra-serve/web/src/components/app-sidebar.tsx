import { useEffect, type ComponentProps } from "react"

import { SettingsMenu } from "@/components/settings-menu"
import {
  Sidebar,
  SidebarContent,
  SidebarFooter,
  SidebarHeader,
} from "@/components/ui/sidebar"
import { ScopePicker } from "@/projects/scope-picker"
import { SearchBox, SessionList } from "@/sessions/session-list"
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

export function AppSidebar(props: ComponentProps<typeof Sidebar>) {
  useListedSessions()
  return (
    <Sidebar {...props}>
      <SidebarHeader className="gap-2 px-3 py-3">
        <SearchBox />
        <ScopePicker />
      </SidebarHeader>
      <SidebarContent>
        <SessionList />
      </SidebarContent>
      <SidebarFooter className="border-t p-0">
        <SettingsMenu />
      </SidebarFooter>
    </Sidebar>
  )
}
