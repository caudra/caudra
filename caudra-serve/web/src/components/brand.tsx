import { cn } from "cn"

/** The page's name behind its icon, or the icon alone where the whole name has no room. */
export function Brand({ className }: { className?: string }) {
  return (
    <h1 className={cn("flex h-5 min-w-0 flex-wrap items-center gap-x-2 overflow-hidden text-sm font-medium", className)}>
      <img src="/favicon.svg" alt="" className="size-5 shrink-0 rounded-sm" />
      Caudra
    </h1>
  )
}
