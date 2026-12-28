import { useId } from "react"
import { CheckIcon, SaveIcon, XIcon } from "lucide-react"

import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Dialog, DialogBody, DialogClose, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Label } from "#web/components/ui/label"
import { INLINE_MARK } from "#web/hub-provider-accounts/manage-nodes"
import { BusyIcon } from "#web/memory/busy-icon"
import { SHEET } from "#web/memory/move-dialog"
import { MachineMark } from "#web/nodes/machine-mark"
import { DEFAULT_COLLECTION, type MemoryCollection } from "@/memory/api"
import { changeable, showMemberResults, useMemoryAssignments, type MemberRow, type MemoryAssignmentsFlow } from "@/headless/use-memory-assignments"
import { SELF_NODE } from "@/lib/node"
import { THIS_HUB } from "@/library/text"
import {
  adds,
  CANCEL,
  DONE,
  GENERAL_ELSEWHERE,
  hubVisibility,
  LOADING_NODES,
  MANAGE_DETAIL,
  manageTitle,
  MEMBER_OUTCOMES,
  memberReason,
  membersSaved,
  NO_GRANT_DETAIL,
  NO_MEMORY_GRANT,
  NO_NODES,
  removes,
  SAVE,
  SAVING,
  SHARE_DEFAULT_DETAIL,
  STALE_CATALOG,
  syncsExisting,
  WHEN_ONLINE,
} from "@/memory/text"
import { divided } from "@/spaces/model"
import { OFFLINE, ONLINE, useApp } from "@/store"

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
            <Checkbox id={`${id}-${row.id}`} checked={chosen} disabled={!changeable(row) || flow.saving} onCheckedChange={(checked) => flow.choose(row, checked === true)} aria-describedby={detail ? `${id}-${row.id}-detail` : undefined} className="mt-0.5 pointer-coarse:mt-0" />
            <div className="flex min-w-0 flex-1 flex-col gap-1">
              <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
                <Label htmlFor={`${id}-${row.id}`} className="font-medium break-words"><MachineMark node={row.id} />{row.label}</Label>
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

/** What saving changes: the nodes it adds and removes, and the notes already in the collection that sync to the ones
 * added. */
function Plan({ flow, notes, name }: { flow: MemoryAssignmentsFlow; notes: number; name: string }) {
  const labels = (rows: readonly MemberRow[]) => rows.map((row) => row.label)
  if (flow.changes === 0) return null
  return (
    <div role="status" className="flex flex-col gap-1 text-sm" data-testid="memory-members-plan">
      {flow.hubChanged && <p>{hubVisibility(name, flow.hubChosen)}</p>}
      {flow.plan.add.length > 0 && <p data-testid="memory-members-adds">{adds(labels(flow.plan.add))}</p>}
      {flow.plan.remove.length > 0 && <p data-testid="memory-members-removes">{removes(labels(flow.plan.remove))}</p>}
      {flow.plan.add.length > 0 && notes > 0 && <p className="text-muted-foreground" data-testid="memory-members-impact">{syncsExisting(notes, labels(flow.plan.add))}</p>}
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
              <span className="font-medium break-words"><MachineMark node={result.node} className={INLINE_MARK} />{result.node === SELF_NODE ? THIS_HUB : flow.label(result.node)}</span>
              <StatusPill size="sm" tone={result.outcome === "refused" ? "error" : "ok"} label={MEMBER_OUTCOMES[result.outcome]} />
            </div>
            {reason && <p className="text-xs text-muted-foreground">{reason}</p>}
          </li>
        )
      })}
    </ul>
  )
}

/** Local session visibility and the nodes that sync one shared collection, saved in one step. */
export function MembersDialog({ collection, onClose, onChanged }: { collection: MemoryCollection; onClose: () => void; onChanged: (notice: string | null) => void }) {
  const flow = useMemoryAssignments(collection.id)
  const several = useApp(({ spaces }) => spaces !== null && divided(spaces))
  const hubId = useId()
  const save = async () => {
    const results = await flow.save()
    if (results === null) return
    const refused = results.some((result) => result.outcome === "refused")
    onChanged(refused ? null : membersSaved(collection.id))
    if (!showMemberResults(results)) onClose()
  }
  return (
    <Dialog open onOpenChange={(open) => { if (!open && !flow.saving) onClose() }}>
      <DialogContent className={SHEET} data-testid="memory-members">
        <DialogHeader>
          <DialogTitle>{manageTitle(collection.id)}</DialogTitle>
          <DialogDescription>{MANAGE_DETAIL}</DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-3">
          {collection.id === DEFAULT_COLLECTION && flow.step === "targets" && <Notice tone="warning" data-testid="memory-share-default">{SHARE_DEFAULT_DETAIL}</Notice>}
          {flow.failure && <Notice tone="danger" role="alert" data-testid="memory-members-failed">{flow.failure}</Notice>}
          {flow.moved && <Notice tone="warning" role="alert" data-testid="memory-members-moved">{STALE_CATALOG}</Notice>}
          {flow.reply === null && !flow.failure && <p role="status" className="text-muted-foreground">{LOADING_NODES}</p>}
          {flow.reply !== null && flow.step === "targets" && (
            <>
              <div className="flex items-center gap-3 border-b pb-3">
                <Checkbox id={hubId} checked={flow.hubChosen} disabled={flow.saving} onCheckedChange={(on) => flow.chooseHub(on === true)} data-testid="memory-members-hub" />
                <Label htmlFor={hubId}><MachineMark node={SELF_NODE} />{THIS_HUB}</Label>
              </div>
              <Targets flow={flow} />
              {several && flow.rows.length > 0 && <p className="text-xs text-muted-foreground" data-testid="memory-members-spaces">{GENERAL_ELSEWHERE}</p>}
              <Plan flow={flow} notes={collection.note_count} name={collection.id} />
            </>
          )}
          {flow.step === "results" && <Results flow={flow} />}
        </DialogBody>
        <DialogFooter>
          {flow.step === "targets" ? (
            <>
              <DialogClose asChild><Button variant="outline" disabled={flow.saving} className="pointer-coarse:min-h-11"><XIcon />{CANCEL}</Button></DialogClose>
              <Button disabled={flow.saving || flow.changes === 0} onClick={() => void save()} className="pointer-coarse:min-h-11" data-testid="memory-members-save"><BusyIcon busy={flow.saving} icon={SaveIcon} />{flow.saving ? SAVING : SAVE}</Button>
            </>
          ) : (
            <DialogClose asChild><Button className="pointer-coarse:min-h-11" data-testid="memory-members-done"><CheckIcon />{DONE}</Button></DialogClose>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
