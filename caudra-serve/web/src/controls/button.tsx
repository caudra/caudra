import { lazy, Suspense } from "react"

const ControlsPanel = lazy(() => import("#web/controls/panel"))

export const SESSION_CONTROLS = "Controls"

/** The session's view settings and the native controls it lists. It is fixed
 * to the page, so it mounts outside the status strip that holds its button. */
export function SessionControlsPanel({ sessionId, close }: { sessionId: string; close: () => void }) {
  return (
    <Suspense fallback={null}>
      <ControlsPanel sessionId={sessionId} close={close} />
    </Suspense>
  )
}
