import { cn } from "cn"
import { XIcon, type LucideIcon } from "lucide-react"
import { useId, type ComponentProps, type ReactNode } from "react"

import { StickyScope } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { usePhoneLayout } from "#web/hooks/use-mobile"

export function SidePanel({ icon: Icon, title, description, actions, closeLabel, onClose, className, children, onKeyDown, ...props }: Omit<ComponentProps<"aside">, "title"> & {
  icon?: LucideIcon
  title: ReactNode
  description: ReactNode
  actions?: ReactNode
  closeLabel: string
  onClose: () => void
}) {
  const phone = usePhoneLayout()
  const titleId = useId()
  return (
    <aside
      role="dialog"
      aria-modal="false"
      aria-labelledby={titleId}
      className={cn("fixed z-40 flex flex-col overflow-hidden bg-popover text-sm text-popover-foreground shadow-lg duration-200 animate-in fade-in-0", phone
        ? "bottom-sheet inset-x-0 rounded-t-xl border-t pb-[env(safe-area-inset-bottom)] slide-in-from-bottom-10"
        : "inset-y-0 right-0 w-full max-w-lg border-l slide-in-from-right-10", className)}
      {...props}
      onKeyDown={(event) => {
        onKeyDown?.(event)
        if (!event.defaultPrevented && event.key === "Escape") {
          event.stopPropagation()
          onClose()
        }
      }}
    >
      <header className="@container flex shrink-0 items-start gap-2 p-4">
        <div className="min-w-0 flex-1">
          <h2 id={titleId} className="flex items-center gap-2 font-medium">
            {Icon && <Icon aria-hidden className="size-4 shrink-0 text-muted-foreground" />}
            {title}
          </h2>
          <p className="text-xs text-muted-foreground">{description}</p>
        </div>
        {actions}
        <Button variant="ghost" size="icon" className="size-11 shrink-0" aria-label={closeLabel} onClick={onClose}>
          <XIcon />
        </Button>
      </header>
      {children}
    </aside>
  )
}

export function SidePanelBody({ className, children, ...props }: ComponentProps<"div">) {
  return <div className={cn("min-h-0 flex-1 overflow-y-auto [--sticky-surface:var(--popover)]", className)} {...props}><StickyScope>{children}</StickyScope></div>
}

export function SidePanelFooter({ className, ...props }: ComponentProps<"div">) {
  return <div className={cn("shrink-0", className)} {...props} />
}
