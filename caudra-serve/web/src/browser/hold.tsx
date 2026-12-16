import { useState, type FormEvent } from "react"
import { OctagonXIcon, Undo2Icon } from "lucide-react"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { handBack, holdText } from "@/browser/hold"
import { MAX_NOTE_CHARS, type ClientMessage, type TabHold } from "@/browser/schema"
import { Control } from "./control"

export const NOTE = "Tell the agent what you did, optional"
export const HAND_BACK = "Hand back"
export const STOP_WAITING = "Stop the agent here"

/** What the user does with a tab, or the desktop `held` names, they took from a session that
 * waits for it: hand it back with a note, or keep it and tell the agent to stop using it. */
export function HoldBar({
  hold,
  send,
  unavailable,
  held
}: {
  hold: TabHold
  send: (message: ClientMessage) => void
  unavailable: string | null
  held?: string
}) {
  const [note, setNote] = useState("")
  const giveBack = (event: FormEvent) => {
    event.preventDefault()
    if (unavailable) return
    send(handBack(note))
    setNote("")
  }
  return (
    <div className="browser-run" data-testid="browser-hold">
      <Notice tone="info" role="status">
        {holdText(hold, held)}
      </Notice>
      <div className="browser-run-bar">
        <form className="browser-run-steer" onSubmit={giveBack}>
          <Input
            aria-label={NOTE}
            placeholder={NOTE}
            value={note}
            maxLength={MAX_NOTE_CHARS}
            onChange={(event) => setNote(event.target.value)}
            autoComplete="off"
          />
          <Button type="submit" size="sm" disabled={!!unavailable}>
            <Undo2Icon />
            {HAND_BACK}
          </Button>
        </form>
        <Control
          aria-label={STOP_WAITING}
          title={STOP_WAITING}
          unavailable={unavailable}
          onClick={() => send({ type: "stopWaiting" })}
        >
          <OctagonXIcon />
          <span className="browser-label">{STOP_WAITING}</span>
        </Control>
      </div>
    </div>
  )
}
