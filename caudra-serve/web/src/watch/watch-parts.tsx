import { useMemo, useState, type ReactNode } from "react"

import { Button } from "#web/components/ui/button"
import { ServicesContext, type ChatServices } from "@/chat/transcript"
import type { CommissionView } from "@/inbox/api"
import { cancellable, COMMISSION_DECIDED, guidable } from "@/inbox/model"
import { failureText, useApp } from "@/store"
import { unavailableText, type Availability, type Watch } from "@/watch/machine"
import { AskReason, type Asked } from "#web/inbox/inbox-panel"
import { CommissionGuide } from "./commission-guide"

export const READING = "Reading the commission from the hub…"
export const CONNECTING = "Connecting to the session…"

function availabilityText(availability: Availability): string | null {
  switch (availability.kind) {
    case "reading":
      return READING
    case "connecting":
      return CONNECTING
    case "live":
      return null
    case "unavailable":
      return unavailableText(availability.reason)
  }
}

/** What the hub refused, and why the view shows no work while it shows none. */
export function WatchStatus({ watch }: { watch: Watch }) {
  const status = availabilityText(watch.availability)
  return (
    <>
      {watch.hubError && (
        <p role="alert" className="text-xs text-destructive" data-testid="watch-hub-error">
          {watch.hubError}
        </p>
      )}
      {status && (
        <p role="status" className="text-sm text-muted-foreground" data-testid="watch-availability">
          {status}
        </p>
      )}
    </>
  )
}

/** The rows of a watched session, which ask nothing of the chat around them. */
export function WatchedSession({ watch, children }: { watch: Watch; children: ReactNode }) {
  const session = watch.view?.live?.session ?? ""
  const services = useMemo<ChatServices>(() => ({ sessionId: session, childConversation: true }), [session])
  return <ServicesContext value={services}>{children}</ServicesContext>
}

/** The owner's say over a watched commission: guidance, and cancel with a reason. */
export function WatchSteering({ view }: { view: CommissionView }) {
  const decideCommission = useApp((state) => state.decideCommission)
  const refresh = useApp((state) => state.refresh)
  const [asked, setAsked] = useState<Asked | null>(null)
  const [busy, setBusy] = useState(false)
  const [said, setSaid] = useState<{ text: string; failed: boolean } | null>(null)
  const cancel = async (reason: string) => {
    if (asked === null) return
    setBusy(true)
    setSaid(null)
    try {
      await decideCommission(asked.commission, "cancel", reason)
      setSaid({ text: COMMISSION_DECIDED.cancel, failed: false })
    } catch (error) {
      const failed = failureText(error, refresh)
      setSaid(failed === null ? null : { text: failed, failed: true })
    } finally {
      setAsked(null)
      setBusy(false)
    }
  }
  return (
    <>
      {guidable(view) && <CommissionGuide commission={view} />}
      {cancellable(view) && (
        <Button size="sm" variant="outline" className="self-start" disabled={busy} onClick={() => setAsked({ commission: view, action: "cancel" })} data-testid="watch-cancel">
          Cancel commission
        </Button>
      )}
      {said && (
        <p role={said.failed ? "alert" : "status"} className={said.failed ? "text-sm text-destructive" : "text-sm"} data-testid="watch-said">
          {said.text}
        </p>
      )}
      <AskReason asked={asked} busy={busy} onDecide={(reason) => void cancel(reason)} onClose={() => setAsked(null)} />
    </>
  )
}
