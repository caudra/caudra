import { useState } from "react"
import { ArrowRightLeftIcon, LoaderCircleIcon, TriangleAlertIcon, XIcon } from "lucide-react"
import { toast } from "sonner"

import {
  ABANDON, ABANDON_CONFIRM, ABANDON_DETAIL, ABANDON_TITLE, bytesOf, CANCEL_ALL, CANCEL_ITEM, CLOSE, DONE, jobPill, MOVES_REMOVE, NEEDS_ATTENTION, outcomeText, phaseLabel, progressTitle,
  RECOVERING, running, settlementPill, WAITING, type Settlement, type TransferItem, type TransferJob,
} from "@/computers/transfers"
import { useApp } from "@/store"
import { ServerText } from "#web/components/server-text"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { TransferProgress } from "#web/components/surfaces/transfer-progress"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { sentence } from "./parts"
import { useMachineName } from "./held"

const TALL = "pointer-coarse:min-h-11"
const TRANSFERS = "Transfers"
const ATTENTION_DETAIL = "Caudra couldn't confirm how these ended and keeps trying. Each source computer stays locked until then."
const TEMPLATE_FIRST = "Template for linked computers"

/** The header's pill for the transfer the page shows, or the handoffs that need attention, which opens their dialog. */
export function TransferPill() {
  const job = useApp((state) => state.transferJob)
  const settlements = useApp((state) => state.transferSettlements.length)
  const show = useApp((state) => state.showTransfer)
  if (job === null && settlements === 0) return null
  const busy = running(job)
  const failed = job?.done === true && job.items.some((item) => item.result?.status === "failed")
  const label = job === null ? settlementPill(settlements) : jobPill(job)
  const Icon = busy ? LoaderCircleIcon : job === null || failed ? TriangleAlertIcon : ArrowRightLeftIcon
  return (
    <Button size="sm" variant="outline" className={`${TALL} tabular-nums ${job === null || failed ? "border-amber-500/40 text-amber-700 dark:text-amber-400" : ""}`} onClick={() => show(true)} data-testid="transfer-pill">
      <Icon aria-hidden className={busy ? "animate-spin motion-reduce:animate-none" : undefined} />
      {label}
    </Button>
  )
}

/** The transfer as it goes: each row's phase, bytes and rate, and what it came to, with Cancel for each row and for all.
 * Closing it leaves the header's pill. The handoffs that need attention follow, each with Abandon. */
export function TransferDialog() {
  const job = useApp((state) => state.transferJob)
  const settlements = useApp((state) => state.transferSettlements)
  const error = useApp((state) => state.transferError)
  const show = useApp((state) => state.showTransfer)
  const dismiss = useApp((state) => state.dismissTransfer)
  const cancel = useApp((state) => state.cancelTransfer)
  const name = useMachineName()
  const [cancelling, setCancelling] = useState<number | "all" | null>(null)
  const stop = async (index?: number) => {
    setCancelling(index ?? "all")
    const refusal = await cancel(index)
    setCancelling(null)
    if (refusal) toast.error(sentence(refusal.error))
  }
  const machine = job ? name(job.to) : ""
  return (
    <Dialog open onOpenChange={(open) => { if (!open) show(false) }}>
      <DialogContent className="sm:max-w-lg max-sm:h-[calc(100dvh-2rem)]" data-testid="transfer-dialog">
        <DialogHeader>
          <DialogTitle>{job ? progressTitle(job, machine) : TRANSFERS}</DialogTitle>
          {job?.mode === "move" && <DialogDescription>{MOVES_REMOVE}</DialogDescription>}
        </DialogHeader>
        <DialogBody className="flex flex-col gap-4">
          {job?.recovering && <Notice tone="warning" role="alert">{RECOVERING} <ServerText message={job.recovering} /></Notice>}
          {error && <Notice tone="warning" role="alert" data-testid="transfer-read-failed"><ServerText message={sentence(error.error)} /></Notice>}
          {job && (
            <ul className="flex flex-col divide-y" aria-label={progressTitle(job, machine)} data-testid="transfer-rows">
              {job.items.map((item, index) => <ItemRow key={index} job={job} item={item} index={index} from={name(item.node)} cancelling={cancelling} cancel={() => void stop(index)} />)}
            </ul>
          )}
          {settlements.length > 0 && <Attention settlements={settlements} name={name} />}
        </DialogBody>
        <DialogFooter>
          {running(job) ? (
            <>
              <Button variant="outline" className={TALL} disabled={cancelling !== null} aria-busy={cancelling === "all"} onClick={() => void stop()} data-testid="transfer-cancel-all">{CANCEL_ALL}</Button>
              <Button className={TALL} onClick={() => show(false)} data-testid="transfer-hide">{CLOSE}</Button>
            </>
          ) : job ? (
            <Button className={TALL} onClick={dismiss} data-testid="transfer-done">{DONE}</Button>
          ) : (
            <Button className={TALL} onClick={() => show(false)} data-testid="transfer-hide">{CLOSE}</Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

function ItemRow({ job, item, index, from, cancelling, cancel }: { job: TransferJob; item: TransferItem; index: number; from: string; cancelling: number | "all" | null; cancel: () => void }) {
  const outcome = item.result && outcomeText(item.result, job.mode)
  const bytes = bytesOf(item)
  const renamed = item.proposed_name !== "" && item.proposed_name !== item.name
  const waiting = item.result === null && item.phase === "preparing"
  return (
    <li className="flex min-w-0 flex-col gap-1.5 py-2" data-testid="transfer-row" data-computer={item.name} data-state={item.result?.status ?? item.phase}>
      <span className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <span className="font-medium break-all">{item.name}{renamed && <span className="font-normal text-muted-foreground"> → {item.proposed_name}</span>}</span>
        <span className="text-xs text-muted-foreground">{from}</span>
        {item.dependency && <StatusPill size="sm" label={TEMPLATE_FIRST} />}
        {outcome ? (
          <StatusPill size="sm" tone={outcome.tone} label={outcome.label} data-testid="transfer-outcome" />
        ) : (
          <StatusPill size="sm" tone={waiting ? "muted" : "busy"} icon={waiting ? undefined : LoaderCircleIcon} spin={!waiting} label={waiting ? WAITING : phaseLabel(item)} />
        )}
        {item.result === null && !job.done && (
          <Button size="xs" variant="ghost" className={`ml-auto ${TALL}`} disabled={cancelling !== null} aria-busy={cancelling === index} onClick={cancel} aria-label={`${CANCEL_ITEM} ${item.name}`} data-testid="transfer-cancel-item">
            <XIcon aria-hidden />
            {CANCEL_ITEM}
          </Button>
        )}
      </span>
      {bytes && (
        <TransferProgress
          title={phaseLabel(item)}
          transfer={{ key: `${job.job}/${index}`, done: bytes.done, total: bytes.total, bytesPerSecond: bytes.rate, secondsLeft: bytes.rate ? (bytes.total - bytes.done) / bytes.rate : null }}
        />
      )}
      {outcome?.detail && <p className={outcome.tone === "error" ? "text-xs break-words whitespace-pre-wrap text-destructive" : "text-xs text-muted-foreground"}><ServerText message={sentence(outcome.detail)} /></p>}
    </li>
  )
}

function Attention({ settlements, name }: { settlements: Settlement[]; name: (node: string) => string }) {
  const abandon = useApp((state) => state.abandonSettlement)
  const [asking, setAsking] = useState<Settlement | null>(null)
  const confirm = async (settlement: Settlement) => {
    const refusal = await abandon(settlement)
    if (refusal) toast.error(sentence(refusal.error))
  }
  return (
    <section aria-label={NEEDS_ATTENTION} className="flex flex-col gap-2 rounded-lg border border-amber-500/40 p-3" data-testid="transfer-attention">
      <h3 className="flex items-center gap-1.5 text-sm font-medium"><TriangleAlertIcon aria-hidden className="size-4 text-amber-700 dark:text-amber-400" />{NEEDS_ATTENTION}</h3>
      <p className="text-xs text-muted-foreground">{ATTENTION_DETAIL}</p>
      <ul className="flex flex-col divide-y">
        {settlements.map((settlement) => (
          <li key={`${settlement.job}/${settlement.index}`} className="flex flex-col gap-1 py-2" data-testid="transfer-settlement" data-computer={settlement.name}>
            <span className="flex flex-wrap items-center gap-x-2 gap-y-1">
              <span className="font-medium break-all">{settlement.name}</span>
              <span className="text-xs text-muted-foreground">{name(settlement.from)} → {name(settlement.to)}</span>
              <Button size="xs" variant="ghost" className={`ml-auto text-destructive hover:text-destructive ${TALL}`} onClick={() => setAsking(settlement)} data-testid="transfer-abandon">{ABANDON}</Button>
            </span>
            <p className="text-xs break-words text-muted-foreground"><ServerText message={sentence(settlement.error)} /></p>
          </li>
        ))}
      </ul>
      <ConfirmAction
        title={ABANDON_TITLE}
        detail={ABANDON_DETAIL}
        confirm={ABANDON_CONFIRM}
        open={asking !== null}
        onOpenChange={(open) => { if (!open) setAsking(null) }}
        onConfirm={() => {
          if (asking) void confirm(asking)
          setAsking(null)
        }}
        testId="transfer-abandon-confirm"
      />
    </section>
  )
}
