import { useParams } from "@tanstack/react-router"
import { ArrowLeftIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { WORKSPACE } from "#web/fleet/layout"
import { useLeaveFleet } from "#web/router"
import { AppView } from "./app-view"

/** An app's UI filling the browser tab, at `/app/<name>`, with a way back to the workspace. */
export function AppPage() {
  const { name } = useParams({ from: "/app/$name" })
  const leave = useLeaveFleet()
  return (
    <div className="flex min-h-0 flex-1 flex-col" data-testid="app-page">
      <header className="flex min-h-11 shrink-0 items-center border-b px-2">
        <Button variant="ghost" size="sm" className="pointer-coarse:min-h-11" onClick={leave}>
          <ArrowLeftIcon />
          {WORKSPACE}
        </Button>
      </header>
      <AppView app={name} page />
    </div>
  )
}
