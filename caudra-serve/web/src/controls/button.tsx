import { lazy, Suspense } from "react"

const ControlsPanel = lazy(() => import("#web/controls/panel"))

/** A part of the controls that opens in view. */
export type ControlsSection = "automations"

/** The session's view settings and the native controls it lists. It is fixed
 * to the page, so it mounts outside the status strip that holds its button. */
export function SessionControlsPanel({ sessionId, section, close }: { sessionId: string; section?: ControlsSection; close: () => void }) {
  return (
    <Suspense fallback={null}>
      <ControlsPanel sessionId={sessionId} section={section} close={close} />
    </Suspense>
  )
}
