import { createContext, useContext, useId, type ComponentProps, type ReactNode } from "react"
import { EllipsisVerticalIcon, MaximizeIcon, MessageSquarePlusIcon, MinimizeIcon, PanelLeftIcon, SearchIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { SidebarTrigger, useSidebar } from "#web/components/ui/sidebar"
import { Tooltip, TooltipContent, TooltipTrigger } from "#web/components/ui/tooltip"
import { toggleFullscreen, useFullscreen } from "#web/hooks/use-fullscreen"
import { APP_MENU } from "#web/lib/menu-labels"
import type { MessagingView } from "#web/messaging/search"
import { useAttention } from "#web/attention/context"
import { countText } from "#web/attention/model"
import { ActivityMark, activityLabel } from "#web/sessions/activity-mark"
import { EXIT_FULL_SCREEN, FULL_SCREEN } from "@/navigation/full-screen"
import { useActivityBesidesOpen } from "@/sessions/use-organized"
import type { SpaceId } from "@/spaces/api"
import { useApp } from "@/store"

const TOGGLE_SIDEBAR = "Toggle Sidebar"
export const SEARCH_EVERYTHING = "Search everything"
export const NEW_SESSION = "New session"
const STRIP_BUTTON = "min-h-9 min-w-9 pointer-coarse:min-h-11 pointer-coarse:min-w-11"

/** What the page opens from anywhere: its key handler, its menus and its buttons. */
export interface Shell {
  openPalette: () => void
  newSession: () => void
  openHelp: () => void
  openDevices: () => void
  openProviderAccounts: () => void
  openNodes: () => void
  /** The server's own settings page, as `/settings` edits them in its terminal UI. */
  openSettings: () => void
  openIntegrations: () => void
  openApps: () => void
  openConnect: () => void
  openPush: () => void
  /** The Messaging page, on its overview or `view`. */
  openMessaging: (view?: MessagingView) => void
  /** The editor of the budget of `space`, on the Spaces page. */
  openBudget: (space: SpaceId) => void
  openWebhooks: () => void
  openInbox: () => void
  openIssues: () => void
  askRestart: () => void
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
  const { total } = useAttention()
  const said = total ? `Needs you: ${total}` : activityLabel(besides)
  const marked = said !== ""
  const described = useId()
  return (
    <Button
      variant="ghost"
      size={marked ? "sm" : "icon-sm"}
      className={marked ? "gap-1.5 px-1.5" : undefined}
      aria-label={TOGGLE_SIDEBAR}
      aria-describedby={marked ? described : undefined}
      onClick={toggleSidebar}
      data-sidebar="trigger"
      data-testid="drawer-toggle"
    >
      <PanelLeftIcon />
      <span aria-hidden className="contents">
        {total ? <span className="text-xs font-medium tabular-nums">{countText(total)}</span> : <ActivityMark activity={besides} />}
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
    <Tipped tip={SEARCH_EVERYTHING} side={tip}>
      <Button variant="ghost" size="icon-sm" aria-label={SEARCH_EVERYTHING} disabled={!online} onClick={openPalette}>
        <SearchIcon />
      </Button>
    </Tipped>
  )
}

export function NewSessionButton({ tip }: { tip?: TipSide }) {
  const { newSession } = useShell()
  const online = useApp((state) => state.connection === "online")
  return (
    <Tipped tip={NEW_SESSION} side={tip}>
      <Button variant="ghost" size="icon-sm" aria-label={NEW_SESSION} disabled={!online} onClick={newSession}>
        <MessageSquarePlusIcon />
      </Button>
    </Tipped>
  )
}

/** The phone's menu for what the wide sidebar's buttons do, at the end of each panel's top row, and for full screen where the browser offers it. */
export function AppMenu() {
  const { openPalette, newSession } = useShell()
  const online = useApp((state) => state.connection === "online")
  const fullscreen = useFullscreen()
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button className={STRIP_BUTTON} variant="ghost" size="icon-sm" aria-label={APP_MENU}>
          <EllipsisVerticalIcon />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        <DropdownMenuItem disabled={!online} onSelect={openPalette}>
          <SearchIcon />
          {SEARCH_EVERYTHING}
        </DropdownMenuItem>
        <DropdownMenuItem disabled={!online} onSelect={newSession}>
          <MessageSquarePlusIcon />
          {NEW_SESSION}
        </DropdownMenuItem>
        {fullscreen !== null && (
          <DropdownMenuItem onSelect={toggleFullscreen}>
            {fullscreen ? <MinimizeIcon /> : <MaximizeIcon />}
            {fullscreen ? EXIT_FULL_SCREEN : FULL_SCREEN}
          </DropdownMenuItem>
        )}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}
