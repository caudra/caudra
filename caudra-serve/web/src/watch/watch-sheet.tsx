import { useMemo, useState } from "react"

import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import { Sheet, SheetBody, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { MessageList } from "#web/chat/message-list"
import { ServicesContext, useWatchedTranscript, type ChatServices } from "@/chat/transcript"
import type { CommissionNote } from "@/inbox/api"
import { cancellable, COMMISSION_DECIDED, guidable, remoteTitle, STATE_LABELS } from "@/inbox/model"
import { failureText, useApp } from "@/store"
import { unavailableText, type Availability } from "@/watch/machine"
import { formatTime } from "#web/devices/devices-panel"
import { AskReason, type Asked } from "#web/inbox/inbox-panel"
import { CommissionGuide } from "./commission-guide"

export const WATCH_DETAIL = "Read-only. Closing this view leaves the work running."
export const SHOW_WHOLE = "Show whole conversation"
export const SHOW_COMMISSION = "Show only this commission"
export const READING = "Reading the commission from the hub…"
export const CONNECTING = "Connecting to the session…"
const NOTE_LABELS: Record<CommissionNote["kind"], string> = {
  progress: "Progress",
  question: "Question",
  blocked: "Blocked",
  guidance: "Guidance",
}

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

/** The owner's read-only live view of one commission's work, with the hub's
 * word on it, guidance and cancel. Closing it does nothing to the work. */
export function WatchSheet() {
  const watch = useApp((state) => state.watching)
  const closeWatch = useApp((state) => state.closeWatch)
  const scopeWatch = useApp((state) => state.scopeWatch)
  const decideCommission = useApp((state) => state.decideCommission)
  const refresh = useApp((state) => state.refresh)
  const transcript = useWatchedTranscript()
  const [asked, setAsked] = useState<Asked | null>(null)
  const [busy, setBusy] = useState(false)
  const [said, setSaid] = useState<{ text: string; failed: boolean } | null>(null)
  const view = watch?.view ?? null
  const session = view?.live?.session ?? ""
  const services = useMemo<ChatServices>(() => ({ sessionId: session, childConversation: true }), [session])
  const cancel = async (reason: string) => {
    if (asked === null) return
    setBusy(true)
    setSaid(null)
    try {
      await decideCommission(asked.commission, "cancel", reason)
      setSaid({ text: COMMISSION_DECIDED.cancel, failed: false })
      setAsked(null)
    } catch (error) {
      const failed = failureText(error, refresh)
      setSaid(failed === null ? null : { text: failed, failed: true })
      setAsked(null)
    } finally {
      setBusy(false)
    }
  }
  const close = () => {
    setSaid(null)
    closeWatch()
  }
  const status = watch === null ? null : availabilityText(watch.availability)
  return (
    <Sheet open={watch !== null} onOpenChange={(open) => open || close()}>
      <SheetContent className="sm:max-w-2xl" data-testid="watch-view">
        <SheetHeader>
          <SheetTitle className="break-all" data-testid="watch-title">
            {watch && remoteTitle(view ?? { id: watch.commission, assignee_alias: null }, watch.machine)}
          </SheetTitle>
          <SheetDescription>{WATCH_DETAIL}</SheetDescription>
        </SheetHeader>
        {watch && (
          <SheetBody className="flex min-h-0 flex-1 flex-col gap-3">
            {view && (
              <div className="flex flex-wrap items-center gap-2" data-testid="watch-hub-state">
                <Badge variant="secondary">{STATE_LABELS[view.state]}</Badge>
                {view.live && <span className="text-xs text-muted-foreground">Attempt {view.live.attempt}</span>}
                {(view.reason ?? view.result ?? view.progress) && <span className="text-sm break-words">{view.reason ?? view.result ?? view.progress}</span>}
              </div>
            )}
            {view && view.notes.length > 0 && (
              <ol className="flex max-h-32 flex-col gap-1 overflow-y-auto text-sm" data-testid="watch-notes">
                {view.notes.map((note) => (
                  <li key={note.seq} className="break-words">
                    <span className="text-xs text-muted-foreground" title={formatTime(note.created_ms)}>
                      {NOTE_LABELS[note.kind]}
                      {note.interrupt ? " (interrupt)" : ""}:{" "}
                    </span>
                    {note.body}
                  </li>
                ))}
              </ol>
            )}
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
            {watch.target !== null && (
              <Button
                size="sm"
                variant="outline"
                className="self-start"
                onClick={() => scopeWatch(watch.scope === "commission" ? "whole" : "commission")}
                data-testid="watch-scope"
              >
                {watch.scope === "commission" ? SHOW_WHOLE : SHOW_COMMISSION}
              </Button>
            )}
            <div className="flex min-h-72 min-w-0 flex-1 flex-col overflow-hidden rounded-md border" data-testid="watch-transcript">
              <ServicesContext value={services}>
                <MessageList key={`${watch.commission}:${watch.channel}`} transcript={transcript} sessionId={session} running={watch.availability.kind === "live"} />
              </ServicesContext>
            </div>
            {view && guidable(view) && <CommissionGuide key={view.id} commission={view} />}
            {view && cancellable(view) && (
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
          </SheetBody>
        )}
      </SheetContent>
    </Sheet>
  )
}
