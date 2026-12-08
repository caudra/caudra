import { useId } from "react"

import { Notice } from "#web/components/surfaces/notice"
import { StatusPill, type PillTone } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Dialog, DialogBody, DialogClose, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Label } from "#web/components/ui/label"
import { useLibraryCopy, type CopyResult, type CopyStep, type LibraryCopy } from "@/headless/use-library-copy"
import type { LibraryKind } from "@/library/api"
import {
  BACK,
  CANCEL,
  COPY,
  COPY_DETAIL,
  COPY_OUTCOMES,
  COPY_STEPS,
  COPY_WAIT,
  COPYING,
  copySummary,
  copyTitle,
  DONE,
  NEW_SKILLS_FOLDER,
  NO_TARGETS,
  READING_TARGETS,
  WILL_CREATE,
  WILL_REPLACE,
} from "@/library/text"
import type { NodeId } from "@/lib/node"
import { OFFLINE, ONLINE } from "@/store"

const STEPS: CopyStep[] = ["targets", "review", "results"]
const SHEET = "sm:max-w-lg max-sm:h-[calc(100dvh-2rem)]"
const OUTCOME_TONES: Record<CopyResult["outcome"], PillTone> = { created: "ok", replaced: "ok", failed: "error", skipped: "muted" }

function Targets({ flow }: { flow: LibraryCopy }) {
  const id = useId()
  if (flow.rows.length === 0) return <p className="text-muted-foreground">{NO_TARGETS}</p>
  return (
    <ul className="flex flex-col divide-y">
      {flow.rows.map((row) => (
        <li key={row.id} className="flex items-start gap-3 py-2.5" data-testid="library-copy-row" data-node={row.id}>
          <Checkbox id={`${id}-${row.id}`} checked={flow.chosen.has(row.id)} disabled={row.skip !== null} onCheckedChange={(checked) => flow.choose(row, checked === true)} className="mt-0.5 pointer-coarse:mt-0" />
          <div className="flex min-w-0 flex-1 flex-col gap-1">
            <div className="flex flex-wrap items-center gap-2">
              <Label htmlFor={`${id}-${row.id}`} className="font-medium break-words">{row.label}</Label>
              <StatusPill size="sm" tone={row.online ? "ok" : "muted"} label={row.online ? ONLINE : OFFLINE} />
            </div>
            {row.skip && <p className="text-xs text-muted-foreground">{row.skip}</p>}
          </div>
        </li>
      ))}
    </ul>
  )
}

function Review({ flow }: { flow: LibraryCopy }) {
  if (flow.checks === null) return flow.failure ? null : <p role="status" className="text-muted-foreground">{READING_TARGETS}</p>
  return (
    <ul className="flex flex-col divide-y">
      {flow.targets.map((row) => {
        const check = flow.checks?.get(row.id)
        return (
          <li key={row.id} className="flex flex-col gap-1 py-2.5" data-testid="library-copy-review" data-node={row.id} data-plan={check?.state === "ready" ? (check.existing === null ? "create" : "replace") : "skip"}>
            <div className="flex flex-wrap items-center gap-2">
              <span className="font-medium break-words">{row.label}</span>
              {check?.state === "ready" && <StatusPill size="sm" tone={check.existing === null ? "ok" : "warn"} label={check.existing === null ? WILL_CREATE : WILL_REPLACE} />}
              {check?.state === "skipped" && <StatusPill size="sm" label={COPY_OUTCOMES.skipped} />}
            </div>
            {check?.state === "skipped" && <p className="text-xs text-muted-foreground">{check.reason}</p>}
            {check?.state === "ready" && check.startsFolder && <p className="text-xs text-muted-foreground" data-testid="library-copy-folder">{NEW_SKILLS_FOLDER}</p>}
          </li>
        )
      })}
    </ul>
  )
}

function Results({ flow }: { flow: LibraryCopy }) {
  const { results } = flow
  const counts = Object.fromEntries(Object.keys(COPY_OUTCOMES).map((outcome) => [outcome, results.filter((result) => result.outcome === outcome).length]))
  const copying = flow.running ? flow.targets.filter((row) => !results.some((result) => result.node === row.id)) : []
  return (
    <>
      <p role="status" data-testid="library-copy-summary">{copySummary(counts)}</p>
      {flow.running && <p className="text-muted-foreground" data-testid="library-copy-wait">{COPY_WAIT}</p>}
      <ul className="flex flex-col divide-y">
        {results.map((result) => (
          <li key={result.node} className="flex flex-col gap-1 py-2.5" data-testid="library-copy-result" data-node={result.node} data-outcome={result.outcome}>
            <div className="flex flex-wrap items-center gap-2">
              <span className="font-medium break-words">{result.label}</span>
              <StatusPill size="sm" tone={OUTCOME_TONES[result.outcome]} label={COPY_OUTCOMES[result.outcome]} />
            </div>
            {result.reason && <p className="text-xs text-muted-foreground">{result.reason}</p>}
          </li>
        ))}
        {copying.map((row) => (
          <li key={row.id} className="flex flex-wrap items-center gap-2 py-2.5" data-testid="library-copy-result" data-node={row.id} data-outcome="copying">
            <span className="font-medium break-words">{row.label}</span>
            <StatusPill size="sm" tone="muted" label={COPYING} />
          </li>
        ))}
      </ul>
    </>
  )
}

/** Copies one of `source`'s own entries to the nodes chosen: choose them, review which already have their own of the
 * name, then read what each did. */
export function CopyDialog({ source, kind, name, open, onOpenChange }: { source: NodeId; kind: LibraryKind; name: string; open: boolean; onOpenChange: (open: boolean) => void }) {
  const flow = useLibraryCopy(source, kind, name, open)
  return (
    <Dialog open={open} onOpenChange={(next) => { if (!flow.running) onOpenChange(next) }}>
      <DialogContent className={SHEET} showCloseButton={!flow.running} data-testid="library-copy">
        <DialogHeader>
          <DialogTitle>{copyTitle(name)}</DialogTitle>
          <DialogDescription>{COPY_DETAIL}</DialogDescription>
          <ol className="flex gap-3 text-xs text-muted-foreground">
            {STEPS.map((step) => (
              <li key={step} aria-current={flow.step === step ? "step" : undefined} className="aria-[current=step]:font-medium aria-[current=step]:text-foreground">{COPY_STEPS[step]}</li>
            ))}
          </ol>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-3">
          {flow.failure && <Notice tone="danger" role="alert" data-testid="library-copy-failed">{flow.failure}</Notice>}
          {flow.step === "targets" && <Targets flow={flow} />}
          {flow.step === "review" && <Review flow={flow} />}
          {flow.step === "results" && <Results flow={flow} />}
        </DialogBody>
        <DialogFooter>
          {flow.step === "targets" && (
            <>
              <DialogClose asChild><Button variant="outline" className="pointer-coarse:min-h-11">{CANCEL}</Button></DialogClose>
              <Button disabled={flow.targets.length === 0} onClick={() => void flow.review()} className="pointer-coarse:min-h-11" data-testid="library-copy-next">{COPY_STEPS.review}</Button>
            </>
          )}
          {flow.step === "review" && (
            <>
              <Button variant="outline" onClick={() => flow.setStep("targets")} className="pointer-coarse:min-h-11">{BACK}</Button>
              <Button disabled={flow.checks === null} onClick={() => void flow.apply()} className="pointer-coarse:min-h-11" data-testid="library-copy-confirm">{COPY}</Button>
            </>
          )}
          {flow.step === "results" && <DialogClose asChild><Button disabled={flow.running} className="pointer-coarse:min-h-11" data-testid="library-copy-done">{DONE}</Button></DialogClose>}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
