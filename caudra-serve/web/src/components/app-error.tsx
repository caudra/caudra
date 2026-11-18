import type { ErrorComponentProps } from "@tanstack/react-router"
import { RotateCwIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"

/** Stands in for the whole page once rendering it threw, as when a part of
 * it fails to load. */
export function AppError({ error }: ErrorComponentProps) {
  return (
    <div role="alert" data-testid="app-error" className="flex h-dvh flex-col items-center justify-center gap-3 p-6 text-center">
      <h1 className="text-base font-medium">The page hit an error</h1>
      <p className="max-w-prose text-sm break-words text-muted-foreground">{error instanceof Error ? error.message : String(error)}</p>
      <Button onClick={() => location.reload()}>
        <RotateCwIcon aria-hidden />
        Reload
      </Button>
    </div>
  )
}
