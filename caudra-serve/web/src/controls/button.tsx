import { SlidersHorizontalIcon } from "lucide-react"
import { lazy, Suspense, useState } from "react"

import { offersControls } from "@/controls/model"
import { Button } from "@/components/ui/button"
import { sessionFeatures, useApp } from "@/store"

const ControlsPanel = lazy(() => import("@/controls/panel"))

export const SESSION_CONTROLS = "Controls"

/** Opens the session's native controls, for a session that lists any. */
export function SessionControls({ sessionId }: { sessionId: string }) {
  const offered = useApp((state) => offersControls(sessionFeatures(state, sessionId)))
  const [open, setOpen] = useState(false)
  if (!offered) return null
  return (
    <>
      <Button size="sm" variant="outline" onClick={() => setOpen(true)} data-testid="open-controls">
        <SlidersHorizontalIcon />
        <span className="max-md:sr-only">{SESSION_CONTROLS}</span>
      </Button>
      {open && (
        <Suspense fallback={null}>
          <ControlsPanel sessionId={sessionId} close={() => setOpen(false)} />
        </Suspense>
      )}
    </>
  )
}
