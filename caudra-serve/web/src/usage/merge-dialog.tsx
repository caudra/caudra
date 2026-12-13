import { useId, useState, type FormEvent } from "react"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Label } from "#web/components/ui/label"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { useUsageMerge } from "@/headless/use-usage-merge"
import { errorMessage } from "@/lib/error-message"
import type { ProviderNames, UsageMerged } from "@/usage/api"
import type { StaleOn, UsageRow } from "@/usage/fleet"
import { formatCost, formatCount } from "@/usage/format"
import type { BreakdownKey } from "@/usage/query"
import {
  backedUp,
  CANCEL,
  CLOSE,
  LOADING_TARGETS,
  MERGE,
  MERGE_MODEL,
  MERGE_MODEL_HINT,
  MERGE_NODE,
  MERGE_TARGET,
  MERGE_USAGE,
  merged,
  mergeDetail,
  MERGING,
  NO_TARGETS,
  PICK_TARGET,
  PLANNING,
  providerKeyLabel,
  ROWS,
  SUGGESTED,
  TABLE,
  TOKENS,
  TURNS,
  WOULD_MOVE,
  MEASURE_LABELS,
} from "@/usage/text"

const ENTER = "Enter"

/** Moves the usage `row` recorded under a name its node no longer has into a current one: on the one node that
 * recorded it, or on the one picked of several. `done` hears each merge made. */
export function MergeUsageDialog({ row, dimension, names, close, done }: { row: UsageRow | null; dimension: BreakdownKey; names: ProviderNames; close: () => void; done: () => void }) {
  const open = row !== null
  const returnFocus = useFocusReturn(open)
  const stale = row?.staleOn ?? []
  const [at, setAt] = useState(0)
  const on = stale[at] ?? stale[0]
  return (
    <Dialog open={open} onOpenChange={(next) => !next && close()}>
      <DialogContent data-testid="usage-merge-dialog" onCloseAutoFocus={returnFocus}>
        <DialogHeader>
          <DialogTitle>{MERGE_USAGE}</DialogTitle>
          {row !== null && <DialogDescription>{providerKeyLabel(row.label, dimension, names)}</DialogDescription>}
        </DialogHeader>
        {on !== undefined && (
          <MergeForm key={`${on.node} ${on.subject}`} stale={stale} on={on} pickNode={(node) => setAt(stale.findIndex((candidate) => candidate.node === node))} close={close} done={done} />
        )}
      </DialogContent>
    </Dialog>
  )
}

function MergeForm({ stale, on, pickNode, close, done }: { stale: StaleOn[]; on: StaleOn; pickNode: (node: string) => void; close: () => void; done: () => void }) {
  const [picked, setPicked] = useState<string | null>(null)
  const [modelDraft, setModelDraft] = useState("")
  const [model, setModel] = useState("")
  const [pending, setPending] = useState(false)
  const [result, setResult] = useState<UsageMerged | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const { targets, into, plan, merge } = useUsageMerge(on.node, on.subject, picked, model)
  const modelId = useId()
  const ready = plan?.state === "ready" && plan.value.into === into && model === modelDraft && !pending && result === null
  const onSubmit = async (event: FormEvent) => {
    event.preventDefault()
    if (!ready) return
    setPending(true)
    setFailure(null)
    try {
      setResult(await merge())
      done()
    } catch (cause) {
      setFailure(errorMessage(cause))
    } finally {
      setPending(false)
    }
  }
  if (result !== null) {
    const rows = result.tables.reduce((sum, table) => sum + table.rows, 0)
    return (
      <>
        <DialogBody className="flex flex-col gap-2" data-testid="usage-merge-result">
          <p>{merged(rows)}</p>
          {result.backup !== null && <p className="text-xs break-all text-muted-foreground">{backedUp(result.backup)}</p>}
        </DialogBody>
        <DialogFooter>
          <Button type="button" onClick={close} data-testid="usage-merge-close">{CLOSE}</Button>
        </DialogFooter>
      </>
    )
  }
  return (
    <DialogForm onSubmit={(event) => void onSubmit(event)}>
      <DialogBody className="flex flex-col gap-3">
        {targets.state === "ready" && <p className="text-sm text-muted-foreground">{mergeDetail(on.subject, targets.value.kind)}</p>}
        {stale.length > 1 && (
          <div className="flex flex-col gap-1.5">
            <Label>{MERGE_NODE}</Label>
            <Select value={on.node} onValueChange={pickNode} disabled={pending}>
              <SelectTrigger aria-label={MERGE_NODE} data-testid="usage-merge-node"><SelectValue /></SelectTrigger>
              <SelectContent>
                {stale.map((candidate) => <SelectItem key={candidate.node} value={candidate.node}>{candidate.nodeLabel}</SelectItem>)}
              </SelectContent>
            </Select>
          </div>
        )}
        {targets.state === "loading" && <p role="status" className="text-sm text-muted-foreground">{LOADING_TARGETS}</p>}
        {targets.state === "failed" && <Notice tone="danger" role="alert">{targets.message}</Notice>}
        {targets.state === "ready" && targets.value.targets.length === 0 && <Notice tone="info" data-testid="usage-merge-no-targets">{NO_TARGETS}</Notice>}
        {targets.state === "ready" && targets.value.targets.length > 0 && (
          <div className="flex flex-col gap-1.5">
            <Label>{MERGE_TARGET}</Label>
            <Select value={into ?? undefined} onValueChange={setPicked} disabled={pending}>
              <SelectTrigger aria-label={MERGE_TARGET} data-testid="usage-merge-target"><SelectValue placeholder={PICK_TARGET} /></SelectTrigger>
              <SelectContent>
                {targets.value.targets.map((target) => (
                  <SelectItem key={target.name} value={target.name}>
                    {target.name}
                    {target.suggested && <span className="text-xs text-muted-foreground">{SUGGESTED}</span>}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
        )}
        <div className="flex flex-col gap-1.5">
          <Label htmlFor={modelId}>{MERGE_MODEL}</Label>
          <Input
            id={modelId} value={modelDraft} disabled={pending} autoComplete="off" spellCheck={false} aria-describedby={`${modelId}-hint`}
            onChange={(event) => setModelDraft(event.target.value)}
            onBlur={() => setModel(modelDraft)}
            onKeyDown={(event) => {
              if (event.key !== ENTER) return
              event.preventDefault()
              setModel(modelDraft)
            }}
            data-testid="usage-merge-model"
          />
          <p id={`${modelId}-hint`} className="text-xs text-muted-foreground">{MERGE_MODEL_HINT}</p>
        </div>
        {plan?.state === "loading" && <p role="status" className="text-sm text-muted-foreground">{PLANNING}</p>}
        {plan?.state === "failed" && <Notice tone="warning" role="alert" data-testid="usage-merge-plan-failure">{plan.message}</Notice>}
        {plan?.state === "ready" && <Planned plan={plan.value} />}
        {failure !== null && <Notice tone="danger" role="alert" data-testid="usage-merge-failure">{failure}</Notice>}
      </DialogBody>
      <DialogFooter>
        <Button type="button" variant="outline" disabled={pending} onClick={close}>{CANCEL}</Button>
        <Button type="submit" disabled={!ready} data-testid="usage-merge-submit">{pending ? MERGING : MERGE}</Button>
      </DialogFooter>
    </DialogForm>
  )
}

/** What a merge would move from each table. */
function Planned({ plan }: { plan: UsageMerged }) {
  return (
    <div className="flex flex-col gap-1" data-testid="usage-merge-plan">
      <span className="text-sm font-medium">{WOULD_MOVE}</span>
      <table className="w-full text-sm tabular-nums">
        <thead className="text-xs text-muted-foreground">
          <tr>
            <th className="text-left font-normal">{TABLE}</th>
            <th className="text-right font-normal">{ROWS}</th>
            <th className="text-right font-normal">{TOKENS}</th>
            <th className="text-right font-normal">{MEASURE_LABELS.cost}</th>
            <th className="text-right font-normal">{TURNS}</th>
          </tr>
        </thead>
        <tbody>
          {plan.tables.map((table) => (
            <tr key={table.table} data-testid="usage-merge-plan-row">
              <td className="font-mono text-xs">{table.table}</td>
              <td className="text-right">{formatCount(table.rows)}</td>
              <td className="text-right">{formatCount(table.tokens)}</td>
              <td className="text-right">{formatCost(table.cost)}</td>
              <td className="text-right">{formatCount(table.turns)}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}
