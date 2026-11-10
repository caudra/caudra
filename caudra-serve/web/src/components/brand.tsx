import { cn } from "cn"

/** The page's name behind its icon. */
export function Brand({ className }: { className?: string }) {
  return (
    <h1 className={cn("flex min-w-0 items-center gap-2 text-sm font-medium", className)}>
      <img src="/favicon.svg" alt="" className="size-5 shrink-0 rounded-sm" />
      Caudra
    </h1>
  )
}
