import { SlidersHorizontalIcon } from "lucide-react"
import { lazy, Suspense } from "react"

import { Button } from "@/components/ui/button"

const ControlsPanel = lazy(() => import("@/controls/panel"))

export const SESSION_CONTROLS = "Controls"

/** Opens the session's view settings and the native controls it lists. */
export function SessionControls({ open }: { open: () => void }) {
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
  return (
    <Suspense fallback={null}>
      <ControlsPanel sessionId={sessionId} close={close} />
    </Suspense>
  )
}
