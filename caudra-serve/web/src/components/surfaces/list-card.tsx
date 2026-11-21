import { useRef, type ComponentProps, type ReactNode } from "react"
import { cn } from "cn"
import { EllipsisIcon, type LucideIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"

export interface RowAction {
  label: string
  onSelect: () => void
  icon?: LucideIcon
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
        {actions.map(({ label: name, onSelect, icon: Icon, destructive, disabled, movesFocus, testId: itemTestId }) => (
          <DropdownMenuItem
            key={name}
            className="pointer-coarse:min-h-11"
            variant={destructive ? "destructive" : "default"}
            disabled={disabled}
            onSelect={() => {
              opening.current = Boolean(movesFocus)
              onSelect()
            }}
            data-testid={itemTestId}
          >
            {Icon && <Icon aria-hidden />}
            {name}
          </DropdownMenuItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

interface ListCardProps extends Omit<ComponentProps<"li">, "title"> {
  icon: LucideIcon
  title: ReactNode
  /** Short statuses beside the title. */
  pills?: ReactNode
  /** One line under the title. */
  meta?: ReactNode
  /** Opens the row's details when its title is pressed. */
  onOpen?: () => void
  /** Buttons before the menu that must stay in reach, such as a retry. */
  aside?: ReactNode
  menu?: ReactNode
}

/** One item of a list as a card: an icon, its title and statuses, one line about it, and a menu. Anything more goes in `children`, under the line. */
export function ListCard({ icon: Icon, title, pills, meta, onOpen, aside, menu, children, className, ...props }: ListCardProps) {
  return (
    <li className={cn("flex items-start gap-3 rounded-xl border bg-card p-3 text-card-foreground shadow-xs animate-in fade-in-0 duration-200 motion-reduce:animate-none", className)} {...props}>
      <span aria-hidden className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-muted text-muted-foreground">
        <Icon className="size-4" />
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
        {meta && <div className="flex flex-wrap items-center gap-x-1.5 text-xs text-muted-foreground">{meta}</div>}
        {children}
      </div>
      {(aside || menu) && (
        <div className="flex shrink-0 items-center gap-1">
          {aside}
          {menu}
        </div>
      )}
    </li>
  )
}
