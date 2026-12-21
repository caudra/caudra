import { isValidElement, useRef, type HTMLAttributes, type MouseEvent, type ReactElement, type ReactNode } from "react"
import { cn } from "cn"
import { EllipsisIcon, type LucideIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { MenuActions } from "#web/components/ui/menu-parts"
import { INTERACTIVE } from "#web/lib/soft-keyboard"

export interface RowAction {
  label: string
  onSelect: () => void
  visible?: () => boolean
  icon?: LucideIcon
  shortcut?: string
  destructive?: boolean
  disabled?: boolean
  /** It moves the keyboard elsewhere, such as into a dialog, so the menu leaves it there. */
  movesFocus?: boolean
  testId?: string
}

/** The ellipsis button at the end of a row, and the menu of what the row can do. */
export function RowMenu({ label, actions, testId }: { label: string; actions: RowAction[]; testId?: string }) {
  const opening = useRef(false)
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button variant="ghost" size="icon-sm" className="shrink-0 pointer-coarse:size-11" aria-label={label} data-testid={testId}>
          <EllipsisIcon />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent
        align="end"
        onCloseAutoFocus={(event) => {
          if (opening.current) event.preventDefault()
          opening.current = false
        }}
      >
        <MenuActions kind="dropdown" actions={actions} beforeSelect={({ movesFocus }) => { opening.current = Boolean(movesFocus) }} />
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

interface ListCardProps extends Omit<HTMLAttributes<HTMLElement>, "title"> {
  /** A `div` for a card that stands alone rather than in a list. */
  as?: "li" | "div"
  icon: LucideIcon | ReactElement
  title: ReactNode
  /** Short statuses beside the title. */
  pills?: ReactNode
  /** One line under the title. */
  meta?: ReactNode
  /** Opens the row's details when its title is pressed. */
  onOpen?: () => void
  /** A press anywhere on the card outside its controls opens it too, at once, so the first press of a double click
   * opens it as well: waiting to tell the two apart would slow every open. A drag that selects text does not open it.
   * The title stays its one keyboard stop. */
  wholeCard?: boolean
  /** A control before the icon, such as a box that chooses the row. */
  leading?: ReactNode
  /** Buttons before the menu that must stay in reach, such as a retry. */
  aside?: ReactNode
  menu?: ReactNode
}

export function pressedOutsideControls(event: MouseEvent<HTMLElement>) {
  const row = event.currentTarget
  if (!(event.target instanceof Element) || !row.contains(event.target)) return false
  const control = event.target.closest(INTERACTIVE)
  return !(control && row.contains(control)) && document.getSelection()?.isCollapsed !== false
}

/** One item of a list as a card: an icon, its title and statuses, one line about it, and a menu. Anything more goes in `children`, under the line. */
export function ListCard({ as: Root = "li", icon: Icon, title, pills, meta, onOpen, wholeCard = false, leading, aside, menu, children, className, ...props }: ListCardProps) {
  const openCard = wholeCard && onOpen ? (event: MouseEvent<HTMLElement>) => {
    if (pressedOutsideControls(event)) onOpen()
  } : undefined
  return (
    <Root className={cn("flex min-w-0 items-start gap-2 rounded-lg border bg-card p-2.5 text-card-foreground focus-within:border-ring", openCard && "cursor-pointer hover:bg-accent/40", className)} onClick={openCard} {...props}>
      {leading}
      <span aria-hidden className="flex h-8 w-6 shrink-0 items-center justify-center text-muted-foreground">
        {isValidElement(Icon) ? Icon : <Icon className="size-4" />}
      </span>
      <div className="flex min-w-0 flex-1 flex-col gap-0.5">
        <div className="flex min-h-8 flex-wrap items-center gap-x-2 gap-y-1">
          {onOpen ? (
            <button type="button" className="min-w-0 text-left font-medium break-words underline-offset-2 hover:underline" onClick={onOpen}>{title}</button>
          ) : (
            <span className="min-w-0 font-medium break-words">{title}</span>
          )}
          {pills}
        </div>
        {meta && <div className="flex flex-wrap items-center gap-x-1.5 text-xs wrap-anywhere text-muted-foreground">{meta}</div>}
        {children}
      </div>
      {(aside || menu) && (
        <div className="flex shrink-0 items-center gap-1">
          {aside}
          {menu}
        </div>
      )}
    </Root>
  )
}
