import type { ComponentProps, ReactNode } from "react"
import { cn } from "cn"
import type { LucideIcon } from "lucide-react"

/**
 * What a list shows while it has nothing in it: an icon, one line, and what to do about it.
 * A `compact` one is a single muted line, for a section among others on a page.
 */
export function EmptyState({ icon: Icon, action, compact = false, children, className, ...props }: { icon?: LucideIcon; action?: ReactNode; compact?: boolean; children: ReactNode } & ComponentProps<"div">) {
  if (compact)
    return (
      <div className={cn("flex flex-wrap items-center gap-x-2 gap-y-1 py-1 text-sm text-muted-foreground", className)} {...props}>
        {Icon && <Icon aria-hidden className="size-3.5 shrink-0" />}
        <p className="min-w-0 wrap-anywhere">{children}</p>
        {action}
      </div>
    )
  return (
    <div className={cn("flex min-w-0 flex-col items-center gap-2 px-4 py-6 text-center text-sm text-muted-foreground", className)} {...props}>
      {Icon && (
        <Icon aria-hidden className="size-5" />
      )}
      <p className="max-w-full wrap-anywhere text-pretty">{children}</p>
      {action}
    </div>
  )
}
