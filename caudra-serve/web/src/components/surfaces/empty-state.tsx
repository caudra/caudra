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
        <p className="min-w-0">{children}</p>
        {action}
      </div>
    )
  return (
    <div className={cn("flex flex-col items-center gap-2 rounded-xl border border-dashed px-4 py-8 text-center text-sm text-muted-foreground animate-in fade-in-0 duration-200 motion-reduce:animate-none", className)} {...props}>
      {Icon && (
        <span aria-hidden className="flex size-10 items-center justify-center rounded-full bg-muted">
          <Icon className="size-5" />
        </span>
      )}
      <p>{children}</p>
      {action}
    </div>
  )
}
