import { CatchBoundary, type ErrorComponentProps } from "@tanstack/react-router"
import { cn } from "cn"
import { CheckIcon, CopyIcon, RotateCwIcon } from "lucide-react"
import type { ReactNode } from "react"

import { Button } from "#web/components/ui/button"
import { useCopied } from "#web/hooks/use-copied"
import { crashDetails } from "#web/lib/crash-log"

export const TRY_AGAIN = "Try again"
export const RELOAD = "Reload"
export const COPY_DETAILS = "Copy details"
const DETAILS = "Details"
/** Hides what the collapsed sidebar has no room for. */
const RAIL_HIDDEN = "@max-[6rem]:sr-only"
/** Errors a part threw again after a retry. A file that failed to load throws the same one until the page reloads. */
const retried = new WeakSet<Error>()

export const crashText = (part: string) => `${part} hit an error`

export function CrashReport({ part, error, children }: { part: string; error: unknown; children: ReactNode }) {
  const { said, copy } = useCopied()
  return (
    <>
      <h1 className={cn("text-base font-medium", RAIL_HIDDEN)}>{crashText(part)}</h1>
      <p className={cn("max-w-full text-sm break-words text-muted-foreground", RAIL_HIDDEN)}>{error instanceof Error ? error.message : String(error)}</p>
      <div className="flex flex-wrap justify-center gap-2">
        {children}
        <Button variant="outline" title={said ?? undefined} onClick={() => void copy(crashDetails(error), DETAILS)}>
          {said ? <CheckIcon aria-hidden /> : <CopyIcon aria-hidden />}
          <span className={RAIL_HIDDEN}>{COPY_DETAILS}</span>
        </Button>
      </div>
    </>
  )
}

function RegionError({ part, error, reset, className }: Pick<ErrorComponentProps, "error" | "reset"> & { part: string; className?: string }) {
  const again = error instanceof Error && retried.has(error)
  const retry = () => {
    if (error instanceof Error) retried.add(error)
    reset()
  }
  return (
    <div role="alert" data-testid="region-error" className={cn("@container flex min-h-0 flex-1 flex-col overflow-y-auto", className)}>
      <div className="m-auto flex w-full flex-col items-center gap-3 p-4 text-center @max-[6rem]:px-1">
        <CrashReport part={part} error={error}>
          <Button onClick={again ? () => location.reload() : retry}>
            <RotateCwIcon aria-hidden />
            <span className={RAIL_HIDDEN}>{again ? RELOAD : TRY_AGAIN}</span>
          </Button>
        </CrashReport>
      </div>
    </div>
  )
}

/** A part of the page that fails alone: once rendering `children` throws, word of it shows in their place until the user
 * tries again or `resetKey` changes. */
export function Region({ part, resetKey, className, children }: { part: string; resetKey: unknown; className?: string; children: ReactNode }) {
  return (
    <CatchBoundary getResetKey={() => resetKey} errorComponent={({ error, reset }) => <RegionError part={part} error={error} reset={reset} className={className} />}>
      {children}
    </CatchBoundary>
  )
}

/** Stands in for a page whose route threw, with what is around the page left as it was. */
export const PageError = ({ error, reset }: ErrorComponentProps) => <RegionError part="This page" error={error} reset={reset} />
