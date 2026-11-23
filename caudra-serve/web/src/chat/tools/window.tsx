import type { ReactNode } from "react"

import { useFollowingWindow } from "#web/chat/following-window"
import { useLiveTail } from "@/chat/transcript"
import { Button } from "#web/components/ui/button"

export const FOLLOWING = "Following"
export const PAUSED = "Paused"
export const RESUME = "Resume"
export const LIVE_OUTPUT = "Live output"
const NO_OUTPUT = "No output yet."

/** The body of a call, and below it what the call prints while it runs. While
 * `live` it is a window of a few lines that follows the end, and says whether
 * it does; otherwise the same node, unbounded, so nothing remounts when the
 * call settles. The printed tail is read here, so it redraws this leaf alone:
 * the call `id`'s own, or, for a call that call ran, that of the id `child`. */
export function LiveWindow({ id, child, ...window }: { id: string; child?: string; live: boolean; empty: boolean; children?: ReactNode }) {
  return <TailWindow tail={useLiveTail(id, child)} {...window} />
}

/** `children`, then `tail`, in a window that follows its end while `live`.
 * With `fill` it takes the height it is given and scrolls from the start,
 * where a window among other rows waits to be clicked first. */
export function TailWindow({ tail, live, empty, fill = false, children }: { tail: string; live: boolean; empty: boolean; fill?: boolean; children?: ReactNode }) {
  const window = useFollowingWindow(tail, live, fill)
  const { ref, ...capture } = window.props
  return (
    <div className="tool-window" data-live={live || undefined} data-fill={fill || undefined} data-testid="tool-window">
      <div ref={ref} className="tool-window-scroll" {...(live && { ...capture, role: "group", "aria-label": LIVE_OUTPUT })}>
        {children}
        {window.shown && <pre className="tool-tail">{window.shown}</pre>}
        {empty && !window.shown && <p className="text-muted-foreground">{NO_OUTPUT}</p>}
      </div>
      {live && !(empty && !window.shown) && <WindowControl paused={window.paused} resume={window.resume} />}
    </div>
  )
}

/** Whether a live window follows its end, and the way back to it once the reader paused it. */
export function WindowControl({ paused, resume }: { paused: boolean; resume: () => void }) {
  return (
    <p className="tool-window-control" data-paused={paused || undefined}>
      {paused ? (
        <>
          {PAUSED} ·{" "}
          <Button type="button" variant="link" size="xs" className="h-auto px-0 pointer-coarse:min-h-11" onClick={resume}>
            {RESUME}
          </Button>
        </>
      ) : (
        FOLLOWING
      )}
    </p>
  )
}
