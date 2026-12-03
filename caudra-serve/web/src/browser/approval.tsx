import { useState, type FormEvent } from "react"
import { CheckIcon, HandIcon, XIcon } from "lucide-react"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { approvalAsk, approvalOp, reject } from "@/browser/approval"
import { MAX_NOTE_CHARS, type ClientMessage, type TabApproval } from "@/browser/schema"
import { Control } from "./control"
import { usePageSize, type PageFeed } from "./use-browser"

export const REJECT_NOTE = "Tell the agent why, optional"
export const APPROVE = "Approve"
export const REJECT = "Reject"
export const DO_IT_MYSELF = "I'll do it"
const PERCENT = 100

/** What the user does with an op the agent asked them to approve: run it, reject it with a note,
 * or take the tab over to do it by hand. */
export function ApprovalBar({
  approval,
  send,
  unavailable
}: {
  approval: TabApproval
  send: (message: ClientMessage) => void
  unavailable: string | null
}) {
  const [note, setNote] = useState("")
  const refuse = (event: FormEvent) => {
    event.preventDefault()
    if (unavailable) return
    send(reject(approval, note))
    setNote("")
  }
  const approve = (
    <Button size="sm" disabled={!!unavailable} onClick={() => send({ type: "approve", approval: approval.id })}>
      <CheckIcon />
      {APPROVE}
    </Button>
  )
  return (
    <div className="browser-run" data-testid="browser-approval">
      <Notice tone="warning" role="status" action={approve}>
        <span>{approvalAsk(approval)}</span>
        <span className="font-medium whitespace-pre-wrap break-words" data-testid="browser-approval-op">
          {approvalOp(approval)}
        </span>
      </Notice>
      <div className="browser-run-bar">
        <form className="browser-run-steer" onSubmit={refuse}>
          <Input
            aria-label={REJECT_NOTE}
            placeholder={REJECT_NOTE}
            value={note}
            maxLength={MAX_NOTE_CHARS}
            onChange={(event) => setNote(event.target.value)}
            autoComplete="off"
          />
          <Button type="submit" size="sm" variant="outline" disabled={!!unavailable}>
            <XIcon />
            {REJECT}
          </Button>
        </form>
        <Control
          aria-label={DO_IT_MYSELF}
          title={DO_IT_MYSELF}
          unavailable={unavailable}
          onClick={() => send({ type: "takeOverApproval", approval: approval.id })}
        >
          <HandIcon />
          <span className="browser-label">{DO_IT_MYSELF}</span>
        </Control>
      </div>
    </div>
  )
}

const percent = (part: number, whole: number) => `${(part / whole) * PERCENT}%`

/** The element an approval's op works on, outlined over the page where it was when the agent
 * asked. It takes the box the screencast canvas takes, like the run's step overlay. */
export function ApprovalTarget({ feed, rect }: { feed: PageFeed; rect: [number, number, number, number] }) {
  const size = usePageSize(feed)
  if (!size) return null
  return (
    <div className="browser-run-overlay" style={{ aspectRatio: `${size.width} / ${size.height}` }}>
      <div
        className="browser-run-target"
        data-testid="browser-approval-target"
        style={{
          left: percent(rect[0], size.width),
          top: percent(rect[1], size.height),
          width: percent(rect[2], size.width),
          height: percent(rect[3], size.height)
        }}
      />
    </div>
  )
}
