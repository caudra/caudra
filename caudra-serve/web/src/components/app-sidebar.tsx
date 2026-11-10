import { useEffect, type ComponentProps } from "react"
import { MonitorSmartphoneIcon, NetworkIcon } from "lucide-react"

import { useShell } from "@/components/shell"
import { Button } from "@/components/ui/button"
import {
  Sidebar,
  SidebarContent,
  SidebarFooter,
  SidebarHeader,
} from "@/components/ui/sidebar"
import { serverVersion } from "@/lib/server-status"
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
  const version = useApp(serverVersion)
  const online = useApp((state) => state.connection === "online")
  const { openDevices, openNodes } = useShell()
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
      <SidebarFooter className="gap-1 px-2 py-3">
        {online && (
          <Button variant="ghost" size="sm" className="justify-start" data-testid="open-devices" onClick={openDevices}>
            <MonitorSmartphoneIcon />
            Devices
          </Button>
        )}
        {online && (
          <Button variant="ghost" size="sm" className="justify-start" data-testid="open-nodes" onClick={openNodes}>
            <NetworkIcon />
            Nodes
          </Button>
        )}
        <span className="px-2 text-xs text-muted-foreground" data-testid="server-version">
          {version}
        </span>
      </SidebarFooter>
    </Sidebar>
  )
}
