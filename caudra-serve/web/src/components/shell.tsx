import { createContext, useContext, type ComponentProps, type ReactNode } from "react"
import { PlusIcon, SearchIcon } from "lucide-react"

import { Button } from "@/components/ui/button"
import { SidebarTrigger } from "@/components/ui/sidebar"
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip"
import { useApp } from "@/store"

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
