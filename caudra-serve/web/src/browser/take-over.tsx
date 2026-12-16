import { HandIcon } from "lucide-react"
import { Notice } from "#web/components/surfaces/notice"
import type { ClientMessage } from "@/browser/schema"
import { Control } from "./control"

export const ASK_TAKE_OVER = "The agent is driving this tab, so the page ignored that. Take over to use it yourself."
export const ASK_TAKE_OVER_DESKTOP = "The agent is driving this desktop, so it ignored that. Take over to use it yourself."
export const TAKE_OVER = "Take over"
export const KEEP_WATCHING = "Keep watching"

/** What the user sees when they reach for a page or desktop the agent drives: it ignored them,
 * as `ask` says, and one press takes it over. */
export function TakeOverBar({
  send,
  unavailable,
  dismiss,
  ask = ASK_TAKE_OVER
}: {
  send: (message: ClientMessage) => void
  unavailable: string | null
  dismiss: () => void
  ask?: string
}) {
  return (
    <div className="browser-run" data-testid="browser-take-over">
      <Notice
        tone="info"
        role="status"
        action={
          <>
            <Control
              className="browser-button border"
              unavailable={unavailable}
              onClick={() => {
                send({ type: "takeControl" })
                dismiss()
              }}
            >
              <HandIcon />
              {TAKE_OVER}
            </Control>
            <button className="browser-button" onClick={dismiss}>
              {KEEP_WATCHING}
            </button>
          </>
        }
      >
        {ask}
      </Notice>
    </div>
  )
}
