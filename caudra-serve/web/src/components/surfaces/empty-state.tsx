import type { ComponentProps, ReactNode } from "react"
import { cn } from "cn"
import type { LucideIcon } from "lucide-react"

/** What a list shows while it has nothing in it: an icon, one line, and what to do about it. */
export function EmptyState({ icon: Icon, action, children, className, ...props }: { icon: LucideIcon; action?: ReactNode; children: ReactNode } & ComponentProps<"div">) {
  return (
    <div className={cn("flex flex-col items-center gap-2 rounded-xl border border-dashed px-4 py-8 text-center text-sm text-muted-foreground animate-in fade-in-0 duration-200 motion-reduce:animate-none", className)} {...props}>
      <span aria-hidden className="flex size-10 items-center justify-center rounded-full bg-muted">
        <Icon className="size-5" />
      </span>
      <p>{children}</p>
      {action}
    </div>
  )
}
