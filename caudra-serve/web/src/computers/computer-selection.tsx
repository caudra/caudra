import { useEffect, useId, useState, type KeyboardEvent, type MouseEvent } from "react"
import { ArrowRightLeftIcon, CopyIcon, CopyPlusIcon, DownloadIcon, LoaderCircleIcon, PlayIcon, SquareIcon, Trash2Icon, XIcon, type LucideIcon } from "lucide-react"

import type { Computer } from "@/computers/api"
import {
  CLEAR_SELECTION, outcomeLabel, powerOutcome, powerSkip, powerSummary, REMOVE_MANY_DETAIL, removeManyTitle, SELECT_ALL, SELECTED_COMPUTERS, selectComputer,
  selectedLabel, stopDetail, stopTitle, type PowerAction, type PowerOutcome,
} from "@/computers/bulk"
import { chooseAll, NO_SELECTION, prune, range, selectionSummary, toggle, type Chosen, type MachineSelection } from "@/computers/selection"
import { kindOf, STOP_AND_RESET } from "@/computers/templates"
import { DISMISS, isUp } from "@/computers/text"
import { COPY_AS_NEW, COPY_TO, MOVE_TO } from "@/computers/transfers"
import { UPDATE, UPDATE_ALL } from "@/computers/updates"
import type { NodeId } from "@/lib/node"
import { useApp } from "@/store"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Label } from "#web/components/ui/label"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { isTextField } from "#web/lib/soft-keyboard"
import { REMOVE, START, STOP } from "./parts"

const TALL = "pointer-coarse:min-h-11"
const MORE_ACTIONS = "More actions"
/** A phone shows this many of a bar's actions as buttons, and more in a menu. */
const PHONE_BUTTONS = 2
const SELECT_ALL_KEY = "a"
export const SELECTED_TEMPLATES = "Selected templates"

/** The selection across machines' lists, which drops what `shown` no longer holds. */
export function useMachineSelection(shown: readonly string[]) {
  const [selection, setSelection] = useState<MachineSelection>(NO_SELECTION)
  const key = shown.join(" ")
  useEffect(() => {
    setSelection((current) => prune(current, new Set(key === "" ? [] : key.split(" "))))
  }, [key])
  return {
    selection,
    /** Toggles `chosen`, or with `extend` adds the rows of `section` from the last one picked. */
    pick: (section: readonly string[], chosen: string, extend: boolean) => setSelection((current) => (extend ? range(current, section, chosen) : toggle(current, chosen))),
    chooseAll: (section: readonly string[], on: boolean) => setSelection((current) => chooseAll(current, section, on)),
    clear: () => setSelection(NO_SELECTION),
  }
}

/** The keys of one machine's list: Escape leaves everything chosen, and Ctrl or Cmd with A chooses all of `section`. */
export function selectionKeys(selection: ReturnType<typeof useMachineSelection>, section: readonly string[]) {
  return (event: KeyboardEvent<HTMLElement>) => {
    if (event.defaultPrevented || !(event.target instanceof Element) || !event.currentTarget.contains(event.target) || isTextField(event.target)) return
    if (event.key === "Escape" && selection.selection.keys.size > 0) {
      event.preventDefault()
      selection.clear()
    } else if (event.key.toLowerCase() === SELECT_ALL_KEY && (event.metaKey || event.ctrlKey) && !event.altKey && !event.shiftKey && section.length > 0) {
      event.preventDefault()
      selection.chooseAll(section, true)
    }
  }
}

/** Whether a press on a box extends the range, as Shift does on the Board. */
function extending(event: MouseEvent): boolean {
  return event.shiftKey
}

/** The box that chooses every row of one machine's list, named `label`, and the button that updates them all. */
export function MachineBar({ label, section, selection, chooseAll, updateAll, testId = "computers" }: {
  label: string
  section: readonly string[]
  selection: MachineSelection
  chooseAll: (on: boolean) => void
  updateAll?: () => void
  testId?: string
}) {
  const id = useId()
  const count = section.filter((key) => selection.keys.has(key)).length
  const all = count === 0 ? false : count === section.length ? true : "indeterminate"
  return (
    <Sticky className="-mx-4 -mt-1 -mb-1.25 flex flex-wrap items-center gap-x-4 gap-y-2 px-4 py-1" data-testid={`${testId}-machine-bar`}>
      {section.length > 0 && (
        <div className="flex items-center gap-2">
          <Checkbox id={`${id}-all`} checked={all} onCheckedChange={() => chooseAll(count < section.length)} aria-label={label} className="pointer-coarse:size-5" data-testid={`${testId}-select-all`} />
          <Label htmlFor={`${id}-all`} className="text-sm text-muted-foreground">{count > 0 ? selectedLabel(count) : SELECT_ALL}</Label>
        </div>
      )}
      {updateAll && (
        <Button size="sm" variant="outline" className={`ml-auto ${TALL}`} onClick={updateAll} data-testid="computers-update-all">
          <DownloadIcon aria-hidden />
          {UPDATE_ALL}
        </Button>
      )}
    </Sticky>
  )
}

/** A row's box. A press toggles the row, and with Shift adds the rows from the last one picked. */
export function SelectBox({ name, chosen, pick, testId = "computer-select" }: { name: string; chosen: boolean; pick: (extend: boolean) => void; testId?: string }) {
  return (
    <Checkbox
      checked={chosen}
      onClick={(event) => {
        event.preventDefault()
        pick(extending(event))
      }}
      aria-label={selectComputer(name)}
      className="mt-2 pointer-coarse:size-5"
      data-testid={testId}
    />
  )
}

/** A computer chosen on a machine, as the page lists it. */
export interface ChosenComputer {
  node: NodeId
  machine: string | null
  computer: Computer
}

/** One of a bulk bar's actions. */
export interface BarAction {
  label: string
  icon: LucideIcon
  onClick: () => void
  /** Whether this action is the one running. */
  busy?: boolean
  testId: string
  destructive?: boolean
}

export type BulkOutcome = { key: string; name: string; machine?: string | null; outcome: PowerOutcome["outcome"]; label: string; reason?: string | null }

/** A bar stuck to the foot of the page with the actions for what is chosen, and above it what the last action came to.
 * A phone keeps more than two actions in a menu and shows fewer as icons. */
export function BulkFoot({ label, summary, outcomes, dismiss, actions, busy, clear, testId }: {
  label: string
  /** What is chosen, or null to hide the bar while only outcomes show. */
  summary: string | null
  outcomes: { summary: string; items: readonly BulkOutcome[] } | null
  dismiss: () => void
  actions: readonly BarAction[]
  busy: boolean
  clear: () => void
  testId: string
}) {
  const phone = usePhoneLayout()
  const shown = outcomes?.items.filter((item) => item.outcome !== "done") ?? []
  const menu: RowAction[] = actions.map(({ label: name, icon, onClick, testId: id, destructive }) => ({ label: name, icon, onSelect: onClick, testId: id, destructive, disabled: busy, movesFocus: true }))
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
                  {item.machine && <span className="text-muted-foreground">{item.machine}</span>}
                  <span className={item.outcome === "failed" ? "text-destructive" : "text-muted-foreground"}>{item.label}{item.reason && `: ${item.reason}`}</span>
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
      {summary !== null && (
        <div role="toolbar" aria-label={label} className="flex flex-wrap items-center gap-1 rounded-xl border bg-card p-1 pl-3 shadow-sm" data-testid={`${testId}-bar`}>
          <span className="shrink-0 text-sm font-medium tabular-nums" aria-live="polite" data-testid={`${testId}-summary`}>{summary}</span>
          <span className="flex-1" />
          {phone && actions.length > PHONE_BUTTONS ? (
            <RowMenu label={MORE_ACTIONS} actions={menu} testId={`${testId}-more`} />
          ) : (
            actions.map(({ label: name, icon: Icon, onClick, busy: running = false, testId: id, destructive }) => (
              <Button key={id} type="button" size="sm" variant="ghost" className={`shrink-0 ${TALL} ${destructive ? "text-destructive hover:text-destructive" : ""}`} disabled={busy} aria-busy={running} onClick={onClick} title={phone ? name : undefined} data-testid={id}>
                {running ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : <Icon aria-hidden />}
                <span className={phone ? "sr-only" : undefined}>{name}</span>
              </Button>
            ))
          )}
          <Button type="button" size="sm" variant="ghost" className={`shrink-0 ${TALL}`} disabled={busy} onClick={clear} data-testid={`${testId}-clear`}>
            <XIcon aria-hidden />
            {CLEAR_SELECTION}
          </Button>
        </div>
      )}
    </div>
  )
}

/** What a start, stop or remove came to on each computer, by machine. */
interface Outcomes {
  action: PowerAction
  items: { machine: string | null; outcome: PowerOutcome }[]
}

/** Start, stop, update, move, copy and remove for the computers chosen on any machines, stuck to the foot of the page,
 * with what each start, stop or remove came to. */
export function ComputersBulkBar({ chosen, update, move, copy, clear }: { chosen: ChosenComputer[]; update: () => void; move: () => void; copy: () => void; clear: () => void }) {
  const start = useApp((state) => state.startComputer)
  const stop = useApp((state) => state.stopComputer)
  const remove = useApp((state) => state.removeComputer)
  const [busy, setBusy] = useState<PowerAction | null>(null)
  const [outcomes, setOutcomes] = useState<Outcomes | null>(null)
  const [confirming, setConfirming] = useState<{ action: "stop" | "remove"; computers: ChosenComputer[] } | null>(null)
  const run = async (action: PowerAction, computers: readonly ChosenComputer[]) => {
    setBusy(action)
    setOutcomes(null)
    const items = await Promise.all(computers.map(async ({ node, machine, computer }) => {
      const skip = powerSkip(computer, action)
      if (skip !== null) return { machine, outcome: { name: computer.name, outcome: "skipped" as const, reason: skip } }
      const refusal = action === "start" ? await start(node, computer) : action === "stop" ? await stop(node, computer) : await remove(node, computer, isUp(computer))
      return { machine, outcome: powerOutcome(computer.name, refusal) }
    }))
    setBusy(null)
    setOutcomes({ action, items })
  }
  const resets = (computers: readonly ChosenComputer[]) => computers.filter(({ computer }) => kindOf(computer) === "linked" && powerSkip(computer, "stop") === null)
  const stopping = () => {
    if (resets(chosen).length > 0) setConfirming({ action: "stop", computers: chosen })
    else void run("stop", chosen)
  }
  const manyMachines = new Set(chosen.map((item) => item.node)).size > 1
  const actions: BarAction[] = [
    { label: START, icon: PlayIcon, onClick: () => void run("start", chosen), busy: busy === "start", testId: "computers-bulk-start" },
    { label: STOP, icon: SquareIcon, onClick: stopping, busy: busy === "stop", testId: "computers-bulk-stop" },
    { label: UPDATE, icon: DownloadIcon, onClick: update, testId: "computers-bulk-update" },
    { label: MOVE_TO, icon: ArrowRightLeftIcon, onClick: move, testId: "computers-bulk-move" },
    { label: COPY_TO, icon: CopyIcon, onClick: copy, testId: "computers-bulk-copy" },
    { label: REMOVE, icon: Trash2Icon, onClick: () => setConfirming({ action: "remove", computers: chosen }), busy: busy === "remove", testId: "computers-bulk-remove", destructive: true },
  ]
  const asking = confirming?.computers ?? []
  return (
    <>
      <BulkFoot
        label={SELECTED_COMPUTERS}
        summary={selectionSummary(chosen, "computer")}
        outcomes={outcomes && {
          summary: powerSummary(outcomes.action, outcomes.items.map((item) => item.outcome)),
          items: outcomes.items.map(({ machine, outcome }, index) => ({ ...outcome, key: String(index), machine: manyMachines ? machine : null, label: outcomeLabel(outcomes.action, outcome.outcome) })),
        }}
        dismiss={() => setOutcomes(null)}
        actions={actions}
        busy={busy !== null}
        clear={clear}
        testId="computers-bulk"
      />
      <ConfirmAction
        title={confirming?.action === "remove" ? removeManyTitle(asking.length) : stopTitle(asking.length)}
        detail={confirming?.action === "remove" ? REMOVE_MANY_DETAIL : stopDetail(resets(asking).map(({ computer }) => computer.name))}
        confirm={confirming?.action === "remove" ? REMOVE : STOP_AND_RESET}
        open={confirming !== null}
        onOpenChange={(open) => { if (!open) setConfirming(null) }}
        onConfirm={() => {
          if (confirming) void run(confirming.action, confirming.computers)
          setConfirming(null)
        }}
        testId={confirming?.action === "remove" ? "computers-bulk-remove-confirm" : "computers-bulk-stop-confirm"}
      />
    </>
  )
}

/** Copy to another machine, as a mirror or as a template of its own, for the templates chosen on any machines. */
export function TemplatesBulkBar({ chosen, copy, fork, clear }: { chosen: Chosen[]; copy: () => void; fork: () => void; clear: () => void }) {
  const actions: BarAction[] = [
    { label: COPY_TO, icon: CopyIcon, onClick: copy, testId: "templates-bulk-copy" },
    { label: COPY_AS_NEW, icon: CopyPlusIcon, onClick: fork, testId: "templates-bulk-fork" },
  ]
  return <BulkFoot label={SELECTED_TEMPLATES} summary={selectionSummary(chosen, "template")} outcomes={null} dismiss={() => {}} actions={actions} busy={false} clear={clear} testId="templates-bulk" />
}
