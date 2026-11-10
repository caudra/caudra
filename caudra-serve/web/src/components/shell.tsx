import { createContext, useContext, type ComponentProps } from "react"
import { KeyboardIcon, PlusIcon, SearchIcon } from "lucide-react"

import { Button } from "@/components/ui/button"
import { useApp } from "@/store"

/** What the page opens from anywhere: its key handler, its menus and its buttons. */
export interface Shell {
  openPalette: () => void
  newSession: () => void
  openHelp: () => void
  openDevices: () => void
  openNodes: () => void
}

export const ShellContext = createContext<Shell | null>(null)

export function useShell(): Shell {
  const shell = useContext(ShellContext)
  if (!shell) {
    throw new Error("useShell must be used within Shortcuts.")
  }
  return shell
}

type ShellButtonProps = Omit<ComponentProps<typeof Button>, "onClick" | "children">

export function SearchEverythingButton(props: ShellButtonProps) {
  const { openPalette } = useShell()
  const online = useApp((state) => state.connection === "online")
  return (
    <Button variant="ghost" size="icon-sm" aria-label="Search everything" disabled={!online} {...props} onClick={openPalette}>
      <SearchIcon />
    </Button>
  )
}

export function NewSessionButton(props: ShellButtonProps) {
  const { newSession } = useShell()
  const online = useApp((state) => state.connection === "online")
  return (
    <Button variant="ghost" size="icon-sm" aria-label="New session" disabled={!online} {...props} onClick={newSession}>
      <PlusIcon />
    </Button>
  )
}

export function KeyboardShortcutsButton(props: ShellButtonProps) {
  const { openHelp } = useShell()
  return (
    <Button variant="ghost" size="icon-sm" aria-label="Keyboard shortcuts" {...props} onClick={openHelp}>
      <KeyboardIcon />
    </Button>
  )
}
