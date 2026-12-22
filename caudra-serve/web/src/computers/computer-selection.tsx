import { useId, useState, type ReactNode } from "react"
import { DownloadIcon, LoaderCircleIcon, PlayIcon, SquareIcon, XIcon, type LucideIcon } from "lucide-react"

import type { Computer } from "@/computers/api"
import {
  CLEAR_SELECTION, outcomeLabel, SELECT_ALL, selectComputer, powerOutcome, powerSkip, powerSummary, SELECTED_COMPUTERS, selectAllComputers, selectedLabel, stopDetail, stopTitle,
  type PowerAction, type PowerOutcome,
} from "@/computers/bulk"
import { kindOf, STOP_AND_RESET } from "@/computers/templates"
import { DISMISS } from "@/computers/text"
import { UPDATE, UPDATE_ALL } from "@/computers/updates"
import type { NodeId } from "@/lib/node"
import { useApp } from "@/store"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Label } from "#web/components/ui/label"
import { START, STOP } from "./parts"

const TALL = "pointer-coarse:min-h-11"

/** The box that chooses every computer of a machine, and the button that updates them all. */
export function MachineBar({ machine, computers, chosen, choose, updateAll }: { machine: string | null; computers: readonly Computer[]; chosen: ReadonlySet<string>; choose: (ids: ReadonlySet<string>) => void; updateAll: () => void }) {
  const id = useId()
  const count = computers.filter((computer) => chosen.has(computer.id)).length
  const all = count === 0 ? false : count === computers.length ? true : "indeterminate"
  return (
    <div className="flex flex-wrap items-center gap-x-4 gap-y-2" data-testid="computers-machine-bar">
      {computers.length > 0 && (
        <div className="flex items-center gap-2">
          <Checkbox id={`${id}-all`} checked={all} onCheckedChange={() => choose(new Set(count < computers.length ? computers.map((computer) => computer.id) : []))} aria-label={selectAllComputers(machine)} className="pointer-coarse:size-5" data-testid="computers-select-all" />
          <Label htmlFor={`${id}-all`} className="text-sm text-muted-foreground">{count > 0 ? selectedLabel(count) : SELECT_ALL}</Label>
        </div>
      )}
      <Button size="sm" variant="outline" className={`ml-auto ${TALL}`} onClick={updateAll} data-testid="computers-update-all">
        <DownloadIcon aria-hidden />
        {UPDATE_ALL}
      </Button>
    </div>
  )
}

/** A computer's box, which chooses it for the bar's actions. */
export function SelectBox({ name, chosen, choose }: { name: string; chosen: boolean; choose: (on: boolean) => void }) {
  return <Checkbox checked={chosen} onCheckedChange={(checked) => choose(checked === true)} aria-label={selectComputer(name)} className="mt-2 pointer-coarse:size-5" data-testid="computer-select" />
}

/** Update, start and stop for the computers chosen, stuck to the foot of the page, with what each start or stop came to. */
export function ComputersBulkBar({ node, chosen, update, clear }: { node: NodeId; chosen: Computer[]; update: () => void; clear: () => void }) {
  const start = useApp((state) => state.startComputer)
  const stop = useApp((state) => state.stopComputer)
  const [busy, setBusy] = useState<PowerAction | null>(null)
  const [outcomes, setOutcomes] = useState<{ action: PowerAction; items: PowerOutcome[] } | null>(null)
  const [confirming, setConfirming] = useState<Computer[] | null>(null)
  const run = async (action: PowerAction, computers: readonly Computer[]) => {
    setBusy(action)
    setOutcomes(null)
    const call = action === "start" ? start : stop
    const items = await Promise.all(computers.map(async (computer): Promise<PowerOutcome> => {
      const skip = powerSkip(computer, action)
      if (skip !== null) return { name: computer.name, outcome: "skipped", reason: skip }
      return powerOutcome(computer.name, await call(node, computer))
    }))
    setBusy(null)
    setOutcomes({ action, items })
  }
  const stopping = () => {
    const linked = chosen.filter((computer) => kindOf(computer) === "linked" && powerSkip(computer, "stop") === null)
    if (linked.length > 0) setConfirming(chosen)
    else void run("stop", chosen)
  }
  const linkedNames = (confirming ?? []).filter((computer) => kindOf(computer) === "linked" && powerSkip(computer, "stop") === null).map((computer) => computer.name)
  return (
    <>
      <BulkFoot
        label={SELECTED_COMPUTERS}
        count={chosen.length}
        outcomes={outcomes && { summary: powerSummary(outcomes.action, outcomes.items), items: outcomes.items.map((item) => ({ ...item, key: item.name, label: outcomeLabel(outcomes.action, item.outcome) })) }}
        dismiss={() => setOutcomes(null)}
        testId="computers-bulk"
      >
        <BulkButton label={UPDATE} icon={DownloadIcon} onClick={update} disabled={busy !== null} testId="computers-bulk-update" />
        <BulkButton label={START} icon={PlayIcon} onClick={() => void run("start", chosen)} disabled={busy !== null} busy={busy === "start"} testId="computers-bulk-start" />
        <BulkButton label={STOP} icon={SquareIcon} onClick={stopping} disabled={busy !== null} busy={busy === "stop"} testId="computers-bulk-stop" />
        <BulkButton label={CLEAR_SELECTION} icon={XIcon} onClick={clear} disabled={busy !== null} testId="computers-bulk-clear" />
      </BulkFoot>
      <ConfirmAction
        title={stopTitle(confirming?.length ?? 0)}
        detail={stopDetail(linkedNames)}
        confirm={STOP_AND_RESET}
        open={confirming !== null}
        onOpenChange={(open) => { if (!open) setConfirming(null) }}
        onConfirm={() => {
          if (confirming) void run("stop", confirming)
          setConfirming(null)
        }}
        testId="computers-bulk-stop-confirm"
      />
    </>
  )
}

export type BulkOutcome = { key: string; name: string; outcome: PowerOutcome["outcome"]; label: string; reason?: string | null }

/** A bar stuck to the foot of the page with actions for what is chosen, and above it what the last action came to. */
export function BulkFoot({ label, count, outcomes, dismiss, testId, children }: { label: string; count: number; outcomes: { summary: string; items: readonly BulkOutcome[] } | null; dismiss: () => void; testId: string; children: ReactNode }) {
  const shown = outcomes?.items.filter((item) => item.outcome !== "done") ?? []
  return (
    <div className="sticky bottom-0 z-10 -mx-1 flex flex-col gap-2 bg-background/95 px-1 pt-2 pb-[max(0.5rem,env(safe-area-inset-bottom))] backdrop-blur supports-backdrop-filter:bg-background/80">
      {outcomes && (
        <div className="flex flex-col gap-1 rounded-lg border bg-card p-2 pl-3 text-sm" data-testid={`${testId}-outcomes`}>
          <div className="flex items-center gap-2">
            <span role="status" className="flex-1">{outcomes.summary}</span>
            <Button size="sm" variant="ghost" className={TALL} onClick={dismiss}>{DISMISS}</Button>
          </div>
          {shown.length > 0 && (
            <ul className="flex flex-col gap-0.5 text-xs">
              {shown.map((item) => (
                <li key={item.key} className="flex flex-wrap gap-x-2" data-testid={`${testId}-outcome`} data-name={item.name} data-outcome={item.outcome}>
                  <span className="font-medium break-all">{item.name}</span>
                  <span className={item.outcome === "failed" ? "text-destructive" : "text-muted-foreground"}>{item.label}{item.reason && `: ${item.reason}`}</span>
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
      {count > 0 && (
        <div role="toolbar" aria-label={label} className="flex flex-wrap items-center gap-1 rounded-xl border bg-card p-1 pl-3 shadow-sm" data-testid={`${testId}-bar`}>
          <span className="shrink-0 text-sm font-medium tabular-nums" aria-live="polite">{selectedLabel(count)}</span>
          <span className="flex-1" />
          {children}
        </div>
      )}
    </div>
  )
}

/** One of a bulk bar's actions; on a phone only its icon shows. */
export function BulkButton({ label, icon: Icon, onClick, disabled, busy = false, testId }: { label: string; icon: LucideIcon; onClick: () => void; disabled: boolean; busy?: boolean; testId: string }) {
  return (
    <Button type="button" size="sm" variant="ghost" className={`shrink-0 ${TALL}`} disabled={disabled} aria-busy={busy} onClick={onClick} title={label} data-testid={testId}>
      {busy ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : <Icon aria-hidden />}
      <span className="max-sm:sr-only">{label}</span>
    </Button>
  )
}
