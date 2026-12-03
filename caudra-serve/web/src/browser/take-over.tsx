import { HandIcon } from "lucide-react"
import { Notice } from "#web/components/surfaces/notice"
import type { ClientMessage } from "@/browser/schema"
import { Control } from "./control"

export const ASK_TAKE_OVER = "The agent is driving this tab, so the page ignored that. Take over to use it yourself."
export const TAKE_OVER = "Take over"
export const KEEP_WATCHING = "Keep watching"

/** What the user sees when they reach for a page the agent drives: the page ignored them, and
 * one press takes the tab over. */
export function TakeOverBar({
  send,
  unavailable,
  dismiss
}: {
  send: (message: ClientMessage) => void
  unavailable: string | null
  dismiss: () => void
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
        {ASK_TAKE_OVER}
      </Notice>
    </div>
  )
}
