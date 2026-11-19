import { useId, useState } from "react"

import { Button } from "#web/components/ui/button"
import { Textarea } from "#web/components/ui/textarea"
import type { CommissionView, Guided } from "@/inbox/api"
import { failureText, useApp } from "@/store"

export const GUIDE_LABEL = "Guide the assignee"
export const INTERRUPT_LABEL = "Interrupt its current step"
export const GUIDANCE_QUEUED = "Guidance sent. The assignee reads it at its next step."
export const GUIDANCE_INTERRUPTS = "Guidance sent. The assignee stops its current step to read it."
export const GUIDANCE_DOWNGRADED = "Guidance sent without the interrupt: the assignee has not started yet."

function sentText(guided: Guided): string {
  if (guided.downgraded) return GUIDANCE_DOWNGRADED
  return guided.note.interrupt ? GUIDANCE_INTERRUPTS : GUIDANCE_QUEUED
}

/** The owner's guidance for a commission's assignee, sent at the revision
 * the page read. A refusal shows as the hub said it. */
export function CommissionGuide({ commission, onSent }: { commission: CommissionView; onSent?: () => void }) {
  const guide = useApp((state) => state.guideCommission)
  const refresh = useApp((state) => state.refresh)
  const [text, setText] = useState("")
  const [interrupt, setInterrupt] = useState(false)
  const [busy, setBusy] = useState(false)
  const [said, setSaid] = useState<{ text: string; failed: boolean } | null>(null)
  const field = useId()
  const send = async () => {
    setBusy(true)
    setSaid(null)
    try {
      const guided = await guide(commission, { text: text.trim(), interrupt })
      setText("")
      setInterrupt(false)
      setSaid({ text: sentText(guided), failed: false })
      onSent?.()
    } catch (error) {
      const failed = failureText(error, refresh)
      setSaid(failed === null ? null : { text: failed, failed: true })
    } finally {
      setBusy(false)
    }
  }
  return (
    <section className="flex flex-col gap-2" aria-label={GUIDE_LABEL} data-testid="commission-guide">
      <label htmlFor={field} className="text-sm font-medium">
        {GUIDE_LABEL}
      </label>
      <Textarea id={field} value={text} disabled={busy} className="min-h-16 text-base md:text-sm" onChange={(event) => setText(event.target.value)} data-testid="guide-text" />
      <label className="flex items-center gap-2 text-sm">
        <input type="checkbox" checked={interrupt} disabled={busy} onChange={(event) => setInterrupt(event.target.checked)} data-testid="guide-interrupt" />
        {INTERRUPT_LABEL}
      </label>
      <Button size="sm" className="self-start" disabled={busy || text.trim() === ""} onClick={() => void send()} data-testid="send-guidance">
        {busy ? "Sending…" : "Send guidance"}
      </Button>
      {said && (
        <p role={said.failed ? "alert" : "status"} className={said.failed ? "text-sm text-destructive" : "text-sm"} data-testid="guide-said">
          {said.text}
        </p>
      )}
    </section>
  )
}
