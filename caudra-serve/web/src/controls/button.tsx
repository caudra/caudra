import { SlidersHorizontalIcon } from "lucide-react"
import { lazy, Suspense } from "react"

import { offersControls } from "@/controls/model"
import { Button } from "@/components/ui/button"
import { sessionFeatures, useApp } from "@/store"

const ControlsPanel = lazy(() => import("@/controls/panel"))

export const SESSION_CONTROLS = "Controls"

/** Opens the session's native controls, for a session that lists any. */
export function SessionControls({ sessionId, open }: { sessionId: string; open: () => void }) {
  const offered = useApp((state) => offersControls(sessionFeatures(state, sessionId)))
  if (!offered) return null
  return (
    <Button size="sm" variant="outline" title={SESSION_CONTROLS} onClick={open} data-testid="open-controls">
      <SlidersHorizontalIcon />
      <span className="@max-3xl:sr-only">{SESSION_CONTROLS}</span>
    </Button>
  )
}

/** The panel `SessionControls` opens. It is fixed to the page, so it mounts
 * outside the header row that sizes the button. */
export function SessionControlsPanel({ sessionId, close }: { sessionId: string; close: () => void }) {
  const offered = useApp((state) => offersControls(sessionFeatures(state, sessionId)))
  if (!offered) return null
  return (
    <Suspense fallback={null}>
      <ControlsPanel sessionId={sessionId} close={close} />
    </Suspense>
  )
}
