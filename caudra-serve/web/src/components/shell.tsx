import { createContext, useContext, useId, type ComponentProps, type ReactNode } from "react"
import { PanelLeftIcon, PlusIcon, SearchIcon } from "lucide-react"

import { Button } from "@/components/ui/button"
import { SidebarTrigger, useSidebar } from "@/components/ui/sidebar"
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip"
import { ActivityMark, activityLabel } from "@/sessions/activity-mark"
import { useActivityBesidesOpen } from "@/sessions/use-organized"
import { useApp } from "@/store"

const TOGGLE_SIDEBAR = "Toggle Sidebar"

/** What the page opens from anywhere: its key handler, its menus and its buttons. */
export interface Shell {
  openPalette: () => void
  newSession: () => void
  openHelp: () => void
  openDevices: () => void
  openNodes: () => void
  openIntegrations: () => void
  openIssues: () => void
}

export const ShellContext = createContext<Shell | null>(null)

export function useShell(): Shell {
  const shell = useContext(ShellContext)
  if (!shell) {
    throw new Error("useShell must be used within Shortcuts.")
  }
  return shell
}

/** Where a button's tooltip shows. Without one, the button has no tooltip. */
type TipSide = ComponentProps<typeof TooltipContent>["side"]

export function Tipped({ tip, side, children }: { tip: string; side: TipSide; children: ReactNode }) {
  if (side === undefined) return children
  return (
    <Tooltip>
      <TooltipTrigger asChild>{children}</TooltipTrigger>
      <TooltipContent side={side}>{tip}</TooltipContent>
    </Tooltip>
  )
}

export function SidebarToggle({ tip }: { tip?: TipSide }) {
  return (
    <Tipped tip="Toggle sidebar" side={tip}>
      <SidebarTrigger />
    </Tipped>
  )
}

/** The phone's toggle of the sidebar drawer, which marks what the sessions
 * in the drawer do while it is closed. The marks describe the button and
 * leave its name alone. */
export function DrawerToggle() {
  const { toggleSidebar } = useSidebar()
  const besides = useActivityBesidesOpen()
  const said = activityLabel(besides)
  const marked = said !== ""
  const described = useId()
  return (
    <Button
      variant="ghost"
      size={marked ? "sm" : "icon-sm"}
      className={marked ? "gap-1.5 px-1.5" : undefined}
      aria-describedby={marked ? described : undefined}
      onClick={toggleSidebar}
      data-sidebar="trigger"
      data-testid="drawer-toggle"
    >
      <PanelLeftIcon />
      <span className="sr-only">{TOGGLE_SIDEBAR}</span>
      <span aria-hidden className="contents">
        <ActivityMark activity={besides} />
      </span>
      <span id={described} hidden>
        {said}
      </span>
    </Button>
  )
}

export function SearchEverythingButton({ tip }: { tip?: TipSide }) {
  const { openPalette } = useShell()
  const online = useApp((state) => state.connection === "online")
  return (
    <Tipped tip="Search everything" side={tip}>
      <Button variant="ghost" size="icon-sm" aria-label="Search everything" disabled={!online} onClick={openPalette}>
        <SearchIcon />
      </Button>
    </Tipped>
  )
}

export function NewSessionButton({ tip }: { tip?: TipSide }) {
  const { newSession } = useShell()
  const online = useApp((state) => state.connection === "online")
  return (
    <Tipped tip="New session" side={tip}>
      <Button variant="ghost" size="icon-sm" aria-label="New session" disabled={!online} onClick={newSession}>
        <PlusIcon />
      </Button>
    </Tipped>
  )
}
