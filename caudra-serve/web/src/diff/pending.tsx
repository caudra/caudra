import { useEffect, useState } from "react"
import { LoaderCircleIcon } from "lucide-react"

import { cn } from "#web/lib/utils"

/** How long a diff may take before it says so, which a quick one never does. */
export const PENDING_DELAY = 150
export const COMPUTING = "Computing diff…"

/** Where a diff will be, saying it is being computed once that takes a while. `compact` fits a
 * chat card; otherwise it centres in the space a diff tab gives it, or holds `reserve`. */
export function DiffPending({ compact = false, reserve }: { compact?: boolean; reserve?: string }) {
  const [late, setLate] = useState(false)
  useEffect(() => {
    const timer = setTimeout(() => setLate(true), PENDING_DELAY)
    return () => clearTimeout(timer)
  }, [])
  return <div role="status" aria-live="polite" className={cn("flex items-center justify-center gap-2 text-muted-foreground", compact ? "min-h-9 px-2 text-xs" : "min-h-24 flex-1 p-6 text-sm")} style={{ minHeight: reserve }}>
    {late && <><LoaderCircleIcon aria-hidden className="size-4 animate-spin motion-reduce:animate-none" />{COMPUTING}</>}
  </div>
}
