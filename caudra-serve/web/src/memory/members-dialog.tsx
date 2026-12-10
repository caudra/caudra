import { useEffect, useId, useState } from "react"

import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Dialog, DialogBody, DialogClose, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Label } from "#web/components/ui/label"
import { AudienceImpact } from "#web/memory/audience-preflight"
import { PlacementReviewDialog } from "#web/memory/placement-review"
import { HUB_MEMORY, type MemoryCollection, type MemoryCollectionDetail } from "@/memory/api"
import { memoryRefusal } from "@/headless/use-memory-collections"
import { changeable, useMemoryAssignments, type MemberRow, type MemoryAssignmentsFlow } from "@/headless/use-memory-assignments"
import {
  adds,
  BACK,
  CANCEL,
  DONE,
  LOADING_NODES,
  MANAGE_DETAIL,
  manageTitle,
  MEMBER_OUTCOMES,
  memberReason,
  NO_GRANT_DETAIL,
  NO_MEMORY_GRANT,
  NO_NODES,
  NOTHING_TO_SAVE,
  removes,
  REVIEW,
  SAVE,
  SAVING,
  STALE_CATALOG,
  WHEN_ONLINE,
} from "@/memory/text"
import { OFFLINE, ONLINE, useApp } from "@/store"

const SHEET = "sm:max-w-lg max-sm:h-[calc(100dvh-2rem)]"

function rowDetail(row: MemberRow, chosen: boolean): string | null {
  if (!changeable(row)) return NO_GRANT_DETAIL
  return chosen && !row.holds && !row.online ? WHEN_ONLINE : null
}

function Targets({ flow }: { flow: MemoryAssignmentsFlow }) {
  const id = useId()
  if (flow.rows.length === 0) return <p className="text-muted-foreground" data-testid="memory-members-none">{NO_NODES}</p>
  return (
    <ul className="flex flex-col divide-y">
      {flow.rows.map((row) => {
        const chosen = flow.chosen(row)
        const detail = rowDetail(row, chosen)
        return (
          <li key={row.id} className="flex items-start gap-3 py-2.5" data-testid="memory-members-row" data-node={row.id} data-eligible={changeable(row)}>
            <Checkbox id={`${id}-${row.id}`} checked={chosen} disabled={!changeable(row)} onCheckedChange={(checked) => flow.choose(row, checked === true)} aria-describedby={detail ? `${id}-${row.id}-detail` : undefined} className="mt-0.5 pointer-coarse:mt-0" />
            <div className="flex min-w-0 flex-1 flex-col gap-1">
              <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
                <Label htmlFor={`${id}-${row.id}`} className="font-medium break-words">{row.label}</Label>
                <StatusPill size="sm" tone={row.online ? "ok" : "muted"} label={row.online ? ONLINE : OFFLINE} />
                {!row.memory_allowed && <StatusPill size="sm" tone="warn" label={NO_MEMORY_GRANT} />}
              </div>
              {detail && <p id={`${id}-${row.id}-detail`} className="text-xs text-muted-foreground" data-testid="memory-members-detail">{detail}</p>}
            </div>
          </li>
        )
      })}
    </ul>
  )
}

function Review({ flow }: { flow: MemoryAssignmentsFlow }) {
  const labels = (rows: readonly MemberRow[]) => rows.map((row) => row.label)
  return (
    <div className="flex flex-col gap-2" data-testid="memory-members-review">
      {flow.moved && <Notice tone="warning" role="alert" data-testid="memory-members-moved">{STALE_CATALOG}</Notice>}
      {flow.plan.add.length > 0 && <p data-testid="memory-members-adds">{adds(labels(flow.plan.add))}</p>}
      {flow.plan.remove.length > 0 && <p data-testid="memory-members-removes">{removes(labels(flow.plan.remove))}</p>}
      {flow.changes === 0 && <p className="text-muted-foreground">{NOTHING_TO_SAVE}</p>}
    </div>
  )
}

function Results({ flow }: { flow: MemoryAssignmentsFlow }) {
  return (
    <ul className="flex flex-col divide-y">
      {flow.results.map((result) => {
        const reason = memberReason(result.reason)
        return (
          <li key={result.node} className="flex flex-col gap-1 py-2.5" data-testid="memory-members-result" data-node={result.node} data-outcome={result.outcome}>
            <div className="flex flex-wrap items-center gap-2">
              <span className="font-medium break-words">{flow.label(result.node)}</span>
              <StatusPill size="sm" tone={result.outcome === "refused" ? "error" : "ok"} label={MEMBER_OUTCOMES[result.outcome]} />
            </div>
            {reason && <p className="text-xs text-muted-foreground">{reason}</p>}
          </li>
        )
      })}
    </ul>
  )
}

/** Which nodes sync one shared collection: choose them, review the change, then read what the hub did for each. A
 * node without the hub's memory grant shows but cannot join. */
export function MembersDialog({ collection, onClose, onChanged }: { collection: MemoryCollection; onClose: () => void; onChanged: () => void }) {
  const flow = useMemoryAssignments(collection.id, true, onChanged)
  const client = useApp((state) => state.memoryClient)
  const [preview, setPreview] = useState(false)
  const [detail, setDetail] = useState<MemoryCollectionDetail | null>(null)
  const [error, setError] = useState("")
  const adding = flow.plan.add.length > 0
  useEffect(() => {
    setDetail(null)
    setError("")
    if (!adding || flow.step !== "review") return
    const abort = new AbortController()
    void client.collection(HUB_MEMORY, collection.id, abort.signal).then((current) => { if (!abort.signal.aborted) setDetail(current) }, (e: unknown) => { if (!abort.signal.aborted) setError(memoryRefusal(e)) })
    return () => abort.abort()
  }, [adding, flow.step, flow.reply?.revision, client, collection.id])
  if (preview && detail) return <PlacementReviewDialog owner={HUB_MEMORY} collection={detail} addNodes={flow.plan.add.map((row) => row.id)} removeNodes={flow.plan.remove.map((row) => row.id)} onClose={() => setPreview(false)} />
  return (
    <Dialog open onOpenChange={(open) => { if (!open) onClose() }}>
      <DialogContent className={SHEET} data-testid="memory-members">
        <DialogHeader>
          <DialogTitle>{manageTitle(collection.id)}</DialogTitle>
          <DialogDescription>{MANAGE_DETAIL}</DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-3">
          {flow.failure && <Notice tone="danger" role="alert" data-testid="memory-members-failed">{flow.failure}</Notice>}
          {flow.reply === null && !flow.failure && <p role="status" className="text-muted-foreground">{LOADING_NODES}</p>}
          {flow.reply !== null && flow.step === "targets" && <Targets flow={flow} />}
          {flow.step === "review" && <Review flow={flow} />}
          {flow.step === "review" && adding && (detail ? <AudienceImpact collection={detail} add={flow.plan.add} /> : error ? <Notice role="alert" tone="danger">{error}</Notice> : <p role="status">Checking existing notes…</p>)}
          {flow.step === "results" && <Results flow={flow} />}
        </DialogBody>
        <DialogFooter>
          {flow.step === "targets" && (
            <>
              <DialogClose asChild><Button variant="outline" className="pointer-coarse:min-h-11">{CANCEL}</Button></DialogClose>
              <Button disabled={flow.changes === 0} onClick={() => flow.setStep("review")} className="pointer-coarse:min-h-11" data-testid="memory-members-review-open">{REVIEW}</Button>
            </>
          )}
          {flow.step === "review" && (
            <>
              <Button variant="outline" disabled={flow.saving} onClick={() => flow.setStep("targets")} className="pointer-coarse:min-h-11">{BACK}</Button>
              {adding && <Button variant="outline" disabled={flow.saving || !detail} onClick={() => setPreview(true)} data-testid="memory-members-placement">Review first</Button>}
              <Button disabled={flow.saving || flow.changes === 0 || (adding && !detail)} onClick={() => void flow.save()} className="pointer-coarse:min-h-11" data-testid="memory-members-save">{flow.saving ? SAVING : adding ? "Apply sharing" : SAVE}</Button>
            </>
          )}
          {flow.step === "results" && <DialogClose asChild><Button className="pointer-coarse:min-h-11" data-testid="memory-members-done">{DONE}</Button></DialogClose>}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
