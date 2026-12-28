import type { ErrorComponentProps } from "@tanstack/react-router"
import { RotateCwIcon } from "lucide-react"

import { CrashReport, RELOAD } from "#web/components/region"
import { Button } from "#web/components/ui/button"

/** Stands in for the whole page once rendering it threw outside any region
 * that fails alone. */
export function AppError({ error }: ErrorComponentProps) {
  return (
    <div role="alert" data-testid="app-error" className="flex h-dvh flex-col items-center justify-center gap-3 p-6 text-center">
      <CrashReport part="The page" error={error}>
        <Button onClick={() => location.reload()}>
          <RotateCwIcon aria-hidden />
          {RELOAD}
        </Button>
      </CrashReport>
    </div>
  )
}
