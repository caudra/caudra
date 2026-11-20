import { useState, type KeyboardEvent, type PointerEvent, type ReactNode } from "react"
import { flushSync } from "react-dom"
import { EllipsisIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"

type ActionsMenuProps = {
  label: string
  className?: string
  contentClassName?: string
  /** The menu's items, which mount only once the menu is about to open. */
  children: ReactNode
}

/** The ellipsis button of a lane or card and its menu. Until a mouse reaches the button, or a
 * tap, a click or a key opens it, the button stands alone without the menu's machinery, so a
 * board of many cards renders one button for each. */
export function ActionsMenu({ label, className, contentClassName, children }: ActionsMenuProps) {
  const [armed, setArmed] = useState(false)
  const [open, setOpen] = useState(false)
  if (!armed) {
    const openNow = () => {
      setArmed(true)
      setOpen(true)
    }
    return <Button variant="ghost" size="icon-xs" aria-label={label} aria-haspopup="menu" aria-expanded={false} data-state="closed" className={className}
      onPointerEnter={(event: PointerEvent) => { if (event.pointerType !== "touch") flushSync(() => setArmed(true)) }}
      onClick={openNow}
      onKeyDown={(event: KeyboardEvent) => {
        if (event.key !== "ArrowDown") return
        event.preventDefault()
        openNow()
      }}>
      <EllipsisIcon />
    </Button>
  }
  return <DropdownMenu open={open} onOpenChange={setOpen}>
    <DropdownMenuTrigger asChild>
      <Button variant="ghost" size="icon-xs" aria-label={label} className={className}><EllipsisIcon /></Button>
    </DropdownMenuTrigger>
    <DropdownMenuContent align="end" className={contentClassName}>{children}</DropdownMenuContent>
  </DropdownMenu>
}
