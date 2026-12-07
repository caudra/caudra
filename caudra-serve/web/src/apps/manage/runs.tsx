import { useState } from "react"

import type { AppRun, RunStatus } from "@/apps/api"
import { outcomeUnknown, runEffects, runOutcome } from "@/apps/runs"
import { durationText, errorKindText, PRINCIPAL, RUN_STATUS, UNKNOWN_OUTCOME_ADVICE } from "@/apps/text"
import { byteSize } from "@/chat/tools/output"
import { formatTime } from "@/devices/text"
import { useAppRun, type useAppRuns } from "@/headless/use-apps"
import { JsonTree } from "#web/chat/tools/bodies/json-tree"
import { DetailList, DetailRow, DetailSection } from "#web/components/surfaces/details"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Sheet, SheetBody, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { useSmallScreen } from "#web/hooks/use-mobile"
import { RunStatusPill, When } from "./parts"

export const ALL_RUNS = "All"
export const NO_RUNS = "Nothing has called this app yet."
export const LOAD_OLDER = "Load older"
export const LOADING_RUN = "Loading run…"
export const UNKNOWN_OUTCOME = "Caudra does not know whether this run took effect"
export const STILL_STARTED = "This run has not finished"
export const STILL_STARTED_DETAIL =
  "It is still running, or the server stopped before it finished. If it stopped, its state writes did not apply, but its requests may already have reached a service. Check the service before you run it again."
export const NO_EFFECTS = "It sent no requests and opened no sessions."
export const EFFECTS_UNRECORDED = "Caudra records what a run sent only when the run finishes, so it does not know what this run sent."
const STATUS_FILTERS: RunStatus[] = ["completed", "failed", "refused", "started"]
const SHORT_DIGEST = 12

export type RunsFeed = ReturnType<typeof useAppRuns>

export function shortDigest(digest: string): string {
  return digest.slice(0, SHORT_DIGEST)
}

function noneShown(status: RunStatus, loaded: number): string {
  return `No ${RUN_STATUS[status].label.toLowerCase()} runs among the ${loaded} loaded.`
}

function caller(run: Pick<AppRun, "principal" | "principal_id">): string {
  return run.principal_id ? `${PRINCIPAL[run.principal]} ${run.principal_id}` : PRINCIPAL[run.principal]
}

/** The app's run log, newest first, filtered by status over the runs loaded so far. */
export function RunsSection({ feed, openRun }: { feed: RunsFeed; openRun: (run: string) => void }) {
  const [status, setStatus] = useState<RunStatus | null>(null)
  const shown = status === null ? feed.items : feed.items.filter((run) => run.status === status)
  return (
    <div className="flex flex-col gap-3" data-testid="app-runs">
      <div role="group" aria-label="Filter runs by status" className="flex flex-wrap gap-1">
        {[null, ...STATUS_FILTERS].map((filter) => (
          <Button
            key={filter ?? ALL_RUNS}
            size="sm"
            variant={filter === status ? "secondary" : "ghost"}
            aria-pressed={filter === status}
            className="pointer-coarse:min-h-11"
            onClick={() => setStatus(filter)}
          >
            {filter === null ? ALL_RUNS : RUN_STATUS[filter].label}
          </Button>
        ))}
      </div>
      {feed.error && <Notice tone="danger" role="alert">{feed.error}</Notice>}
      {!feed.busy && feed.items.length === 0 && !feed.error && <EmptyState compact>{NO_RUNS}</EmptyState>}
      {status !== null && feed.items.length > 0 && shown.length === 0 && <EmptyState compact>{noneShown(status, feed.items.length)}</EmptyState>}
      {shown.length > 0 && (
        <ul className="flex flex-col divide-y rounded-xl border">
          {shown.map((run) => (
            <li key={run.run}>
              <button
                type="button"
                className="flex w-full flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2 text-left text-sm hover:bg-accent focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11"
                onClick={() => openRun(run.run)}
                data-testid="app-run"
                data-run={run.run}
              >
                <RunStatusPill status={run.status} />
                <span className="font-medium">{run.tool}</span>
                <span className="text-xs text-muted-foreground">{caller(run)}</span>
                <span className="ml-auto flex gap-3 text-xs text-muted-foreground tabular-nums">
                  <When at={run.started_at} />
                  {run.finished_at !== null && <span>{durationText(run.finished_at - run.started_at)}</span>}
                </span>
              </button>
            </li>
          ))}
        </ul>
      )}
      {feed.hasMore && (
        <Button size="sm" variant="outline" className="self-start pointer-coarse:min-h-11" disabled={feed.busy} onClick={feed.more}>
          {LOAD_OLDER}
        </Button>
      )}
    </div>
  )
}

/** What one run did: who called it, when, how it ended and what it reached outside its state. */
export function RunTrace({ run }: { run: AppRun }) {
  const outcome = runOutcome(run)
  const effects = runEffects(run)
  return (
    <div className="flex flex-col gap-4" data-testid="run-trace" data-run={run.run}>
      {outcomeUnknown(run) && (
        <Notice tone="warning" data-testid="run-unknown-outcome">
          <span className="font-medium">{UNKNOWN_OUTCOME}</span>
          <span>{UNKNOWN_OUTCOME_ADVICE}</span>
        </Notice>
      )}
      {run.status === "started" && (
        <Notice tone="info" data-testid="run-started">
          <span className="font-medium">{STILL_STARTED}</span>
          <span>{STILL_STARTED_DETAIL}</span>
        </Notice>
      )}
      <DetailList>
        <DetailRow name="Status"><RunStatusPill status={run.status} /></DetailRow>
        <DetailRow name="Called by">{caller(run)}</DetailRow>
        <DetailRow name="Started">{formatTime(run.started_at)}</DetailRow>
        {run.finished_at !== null && <DetailRow name="Took">{durationText(run.finished_at - run.started_at)}</DetailRow>}
        <DetailRow name="Revision"><code title={run.revision}>{shortDigest(run.revision)}</code></DetailRow>
        {run.occurrence && <DetailRow name="Occurrence"><code className="break-all">{run.occurrence}</code></DetailRow>}
        {run.input_digest && <DetailRow name="Input digest"><code className="break-all">{run.input_digest}</code></DetailRow>}
        {outcome?.resultBytes != null && <DetailRow name="Result">{byteSize(outcome.resultBytes)}</DetailRow>}
      </DetailList>
      {outcome?.error && (
        <DetailSection title="Error">
          <Notice tone="danger" data-testid="run-error">
            <span className="font-medium">{errorKindText(outcome.error.kind)}</span>
            <span className="font-mono whitespace-pre-wrap">{outcome.error.message}</span>
            {outcome.error.line != null && <span>app.ts line {outcome.error.line}{outcome.error.column != null && `, column ${outcome.error.column}`}</span>}
          </Notice>
        </DetailSection>
      )}
      <DetailSection title="Effects">
        {effects.length > 0 ? (
          <JsonTree value={effects} />
        ) : (
          <p className="text-xs text-muted-foreground" data-testid="run-no-effects">
            {run.effects === null ? EFFECTS_UNRECORDED : NO_EFFECTS}
          </p>
        )}
      </DetailSection>
      {outcome && outcome.logs.length > 0 && (
        <DetailSection title="Logs">
          <JsonTree value={outcome.logs} />
        </DetailSection>
      )}
    </div>
  )
}

function LoadedRun({ app, run }: { app: string; run: string }) {
  const view = useAppRun(app, run)
  if (view.state === "loading") return <p role="status" className="text-sm text-muted-foreground">{LOADING_RUN}</p>
  if (view.state === "failed") return <Notice tone="danger" role="alert">{view.message}</Notice>
  return <RunTrace run={view.run} />
}

/** Run `run` of app `app` in a sheet beside the page, or from the bottom on a phone. */
export function RunSheet({ app, run, close }: { app: string; run: string | null; close: () => void }) {
  const phone = useSmallScreen()
  return (
    <Sheet open={run !== null} onOpenChange={(open) => open || close()}>
      <SheetContent side={phone ? "bottom" : "right"} className="max-h-[85dvh] sm:max-w-xl data-[side=right]:max-h-none" data-testid="run-sheet">
        <SheetHeader>
          <SheetTitle>Run</SheetTitle>
          <SheetDescription className="font-mono text-xs break-all">{run}</SheetDescription>
        </SheetHeader>
        <SheetBody className="pb-[calc(1rem+env(safe-area-inset-bottom))]">{run !== null && <LoadedRun key={run} app={app} run={run} />}</SheetBody>
      </SheetContent>
    </Sheet>
  )
}
