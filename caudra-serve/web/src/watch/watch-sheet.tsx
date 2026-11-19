import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import { Sheet, SheetBody, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { MessageList } from "#web/chat/message-list"
import { useWatchedTranscript } from "@/chat/transcript"
import type { CommissionNote } from "@/inbox/api"
import { remoteTitle, STATE_LABELS } from "@/inbox/model"
import { useApp } from "@/store"
import { formatTime } from "#web/devices/devices-panel"
import { WatchedSession, WatchStatus, WatchSteering } from "./watch-parts"

export const WATCH_DETAIL = "Read-only. Closing this view leaves the work running."
export const SHOW_WHOLE = "Show whole conversation"
export const SHOW_COMMISSION = "Show only this commission"
const NOTE_LABELS: Record<CommissionNote["kind"], string> = {
  progress: "Progress",
  question: "Question",
  blocked: "Blocked",
  guidance: "Guidance",
}

/** The owner's read-only live view of one commission's work, with the hub's
 * word on it, guidance and cancel. Closing it does nothing to the work. */
export function WatchSheet() {
  const watch = useApp((state) => state.watching)
  const closeWatch = useApp((state) => state.closeWatch)
  const scopeWatch = useApp((state) => state.scopeWatch)
  const transcript = useWatchedTranscript()
  const view = watch?.view ?? null
  return (
    <Sheet open={watch !== null} onOpenChange={(open) => open || closeWatch()}>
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
            <WatchStatus watch={watch} />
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
              <WatchedSession watch={watch}>
                <MessageList key={`${watch.commission}:${watch.channel}`} transcript={transcript} sessionId={view?.live?.session} running={watch.availability.kind === "live"} />
              </WatchedSession>
            </div>
            {view && <WatchSteering key={view.id} view={view} />}
          </SheetBody>
        )}
      </SheetContent>
    </Sheet>
  )
}
