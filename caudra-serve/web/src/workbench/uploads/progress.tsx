import { useEffect, useState } from "react"
import { CheckIcon, ChevronRightIcon, CircleAlertIcon, PauseIcon, PlayIcon, UploadIcon } from "lucide-react"
import { toast } from "sonner"

import { Button } from "#web/components/ui/button"
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "#web/components/ui/collapsible"
import { Progress } from "#web/components/ui/progress"
import { formatBytes } from "#web/lib/bytes"
import { counted } from "#web/lib/clipboard"
import { statsOf, type Batch, type Stats } from "./batch"
import { cancelUpload, dismissUpload, pauseUpload, resumeUpload, retryFailed, revealUpload, startUpload, useUploadBatch, type UploadStart } from "./store"

/** How long a card of an upload that went through stays once it finished, while no pointer or focus is on it. */
export const DISMISS_AFTER_MS = 5000
const PERCENT = new Intl.NumberFormat(undefined, { style: "percent" })

/** Starts an upload and shows its progress in a card that stays across panels and tabs. */
export function uploadWithProgress(start: UploadStart) {
  const id = startUpload(start)
  toast.custom(toastId => <UploadCard id={id} close={() => toast.dismiss(toastId)} />, { id: `upload-${id}`, duration: Infinity })
}

export function UploadCard({ id, close }: { id: number; close: () => void }) {
  const batch = useUploadBatch(id)
  const [held, setHeld] = useState(false)
  const dismiss = () => { dismissUpload(id); close() }
  const clean = batch?.phase === "finished" && !batch.cancelled && !batch.entries.some(entry => entry.state.kind === "failed")
  useEffect(() => {
    if (!clean || held) return
    const timer = setTimeout(dismiss, DISMISS_AFTER_MS)
    return () => clearTimeout(timer)
  }, [clean, held])
  if (!batch) return null
  const stats = statsOf(batch)
  const finished = batch.phase === "finished"
  const title = titleOf(batch, stats)
  return <section aria-label="Upload" data-testid="upload-card" onPointerEnter={() => setHeld(true)} onPointerLeave={() => setHeld(false)} onFocus={() => setHeld(true)} onBlur={() => setHeld(false)}
    className="w-(--width) rounded-lg border bg-popover p-3 text-sm text-popover-foreground shadow-lg">
    <span className="sr-only" aria-live="polite">{title}</span>
    <header className="flex items-start gap-2">
      {finished ? clean ? <CheckIcon className="mt-0.5 size-4 shrink-0 text-(--git-added)" /> : <CircleAlertIcon className="mt-0.5 size-4 shrink-0 text-destructive" /> : <UploadIcon className="mt-0.5 size-4 shrink-0" />}
      <div className="min-w-0 flex-1">
        <p className="truncate font-medium" title={title}>{title}</p>
        <p className="truncate text-xs text-muted-foreground">
          {formatBytes(stats.bytesDone)} {finished ? "to" : "of"} {finished ? <span className="font-mono">{batch.target || batch.place}</span> : formatBytes(stats.bytes)}
        </p>
      </div>
      {!finished && <span className="text-xs tabular-nums text-muted-foreground">{PERCENT.format(stats.fraction)}</span>}
    </header>
    {!finished && <>
      <Progress value={stats.fraction * 100} aria-label="Upload progress" className="mt-2 h-2" />
      <dl className="mt-2 grid grid-cols-[auto_1fr_auto_1fr] gap-x-2 gap-y-0.5 text-xs tabular-nums">
        <dt className="text-muted-foreground">Files</dt><dd>{stats.filesDone} of {stats.files}</dd>
        <dt className="text-muted-foreground">Speed</dt><dd>{batch.phase === "paused" ? "Paused" : batch.speed === null ? "…" : `${formatBytes(batch.speed)}/s`}</dd>
        <dt className="text-muted-foreground">Size</dt><dd className="truncate">{formatBytes(stats.bytes)}</dd>
        <dt className="text-muted-foreground">Time left</dt><dd>{stats.secondsLeft === null ? "…" : timeLeft(stats.secondsLeft)}</dd>
      </dl>
      {stats.sending.length > 0 && <ul className="mt-2 space-y-1" aria-label="Uploading now">
        {stats.sending.map(entry => <li key={entry.path} className="text-xs">
          <span className="block truncate font-mono text-muted-foreground" title={entry.path}>{entry.path}</span>
          <Progress value={entry.state.kind === "sending" && entry.bytes > 0 ? entry.state.sent / entry.bytes * 100 : 0} aria-label={`Progress of ${entry.path}`} className="mt-0.5 h-0.5" />
        </li>)}
      </ul>}
    </>}
    <Problems stats={stats} />
    <footer className="mt-3 flex flex-wrap justify-end gap-1.5">
      {stats.failed.length > 0 && batch.phase !== "running" && <Button size="xs" variant="outline" onClick={() => retryFailed(id)}>Retry failed</Button>}
      {finished
        ? <>
          {stats.filesDone > 0 && <Button size="xs" variant="outline" onClick={() => { revealUpload(id); dismiss() }}>Show in Files</Button>}
          <Button size="xs" variant="secondary" onClick={dismiss}>Dismiss</Button>
        </>
        : <>
          {batch.phase === "paused"
            ? <Button size="xs" variant="outline" onClick={() => resumeUpload(id)}><PlayIcon />Resume</Button>
            : <Button size="xs" variant="outline" onClick={() => pauseUpload(id)} disabled={batch.cancelled}><PauseIcon />Pause</Button>}
          <Button size="xs" variant="destructive" onClick={() => cancelUpload(id)} disabled={batch.cancelled}>Cancel</Button>
        </>}
    </footer>
  </section>
}

/** The files that failed or were skipped, folded behind their count. */
function Problems({ stats: { failed, skipped } }: { stats: Stats }) {
  const [open, setOpen] = useState(false)
  if (failed.length + skipped.length === 0) return null
  const summary = [failed.length > 0 && `${failed.length} failed`, skipped.length > 0 && `${skipped.length} skipped`].filter(Boolean).join(", ")
  return <Collapsible open={open} onOpenChange={setOpen} className="mt-2">
    <CollapsibleTrigger className="flex items-center gap-1 text-xs text-muted-foreground hover:text-foreground">
      <ChevronRightIcon className="size-3 transition-transform in-data-[state=open]:rotate-90" />{summary}
    </CollapsibleTrigger>
    <CollapsibleContent>
      <ul className="mt-1 max-h-32 space-y-0.5 overflow-auto text-xs" aria-label="Files not uploaded">
        {[...failed, ...skipped].map(entry => <li key={entry.path} className="flex gap-2">
          <span className="min-w-0 flex-1 truncate font-mono" title={entry.path}>{entry.path}</span>
          <span className={entry.state.kind === "failed" ? "text-destructive" : "text-muted-foreground"}>{"reason" in entry.state ? entry.state.reason : ""}</span>
        </li>)}
      </ul>
    </CollapsibleContent>
  </Collapsible>
}

function titleOf(batch: Batch, stats: Stats): string {
  const where = batch.target || batch.place
  if (batch.phase === "running") return batch.cancelled ? "Cancelling the upload…" : `Uploading to ${where}`
  if (batch.phase === "paused") return `Paused the upload to ${where}`
  if (batch.cancelled) return `Cancelled after ${counted(stats.filesDone, "file", "files")}`
  const failed = stats.failed.filter(entry => !entry.folder).length
  return failed > 0 ? `Uploaded ${stats.filesDone} of ${counted(stats.filesDone + failed, "file", "files")}` : `Uploaded ${counted(stats.filesDone, "file", "files")}`
}

/** `seconds` as a rough time left. */
export function timeLeft(seconds: number): string {
  if (seconds < 60) return `${Math.max(1, Math.ceil(seconds))} s`
  const minutes = Math.round(seconds / 60)
  if (minutes < 60) return `about ${minutes} min`
  return `about ${Math.floor(minutes / 60)} h ${minutes % 60} min`
}
