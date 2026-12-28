import { useCallback, useEffect, useId, useState, type ReactNode } from "react"
import { ArrowRightLeftIcon, ChevronRightIcon, CopyIcon, LoaderCircleIcon, PencilIcon, TriangleAlertIcon } from "lucide-react"
import { useShallow } from "zustand/react/shallow"

import type { ComputerRefusal } from "@/computers/api"
import {
  BACK, CHANGED_SINCE, CHOOSE_MACHINE, chosenMirrors, COMPUTERS, dialogTitle, INSTALLED_FIRST, itemNotes, machineFacts, plannedComputers, plannedForks, mirrorNotes, MOVES_REMOVE, nameProblem, NO_OTHER_MACHINE, PLAN_CHANGED,
  READING_MACHINES, RELAYED, renames, REVIEW_AGAIN, REVIEWING, spaceText, startLabel, TEMPLATES, unusable, WILL_SKIP,
  type MirrorPlan, type PlannedComputer, type ReviewedPlan, type TransferMode, type TransferPick, type TransferPlan,
} from "@/computers/transfers"
import type { NodeId } from "@/lib/node"
import { everyMachine, isComputerRefusal, nodeOffline, useApp } from "@/store"
import { ServerText } from "#web/components/server-text"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { Sheet, SheetBody, SheetContent, SheetDescription, SheetFooter, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { MachineMark } from "#web/nodes/machine-mark"
import { OFFLINE } from "./computer-card"
import { useMachineName } from "./held"
import { sentence } from "./parts"

const TALL = "pointer-coarse:min-h-11"
const CANCEL = "Cancel"
const RENAME = "Rename"
const SAME_NAME = "Two of these would get the same name. Choose another."
const RUNNING = "Running"
const DETAIL: Record<TransferMode, string> = {
  move: "Choose where they go. Caudra shows what changes before anything moves.",
  copy: "Choose where the copies go. Caudra shows what changes before anything is copied.",
}
const MIRROR_NOTE = "Stays in sync: new versions reach it on their own."
const FORK_NOTE = "Becomes a template of its own there, with no link to this one."
const DEPENDENCY_NOTE = "Linked computers need it on the new machine."

function taken(name: string, machine: string): string {
  return `${name} is taken on ${machine}, so it gets a new name.`
}

type Probe = { state: "loading" } | { state: "ready"; reviewed: ReviewedPlan } | { state: "failed"; refusal: ComputerRefusal } | { state: "offline" }

/** What to send, as a person chose it: the picks, and for templates how each goes. */
export interface TransferRequest {
  mode: TransferMode
  picks: TransferPick[]
  /** The machine they go to, when chosen already, as by a drop. */
  to?: NodeId
}

/** Why a machine cannot take the picks, null when it can. */
function probeProblem(probe: Probe | undefined): string | null {
  if (probe === undefined || probe.state === "loading") return null
  if (probe.state === "offline") return OFFLINE
  if (probe.state === "failed") return sentence(probe.refusal.error)
  return unusable(probe.reviewed.plan)
}

/** Picks the machine computers or templates go to, then reviews what moving or copying them there does: what stops
 * and restarts, the mirrors installed first, new names, firewalls and space. One button starts exactly that. */
export function TransferSheet({ request, started, close }: { request: TransferRequest; started: () => void; close: () => void }) {
  const { mode, picks } = request
  const plan = useApp((state) => state.planTransfer)
  const start = useApp((state) => state.startTransfer)
  const name = useMachineName()
  const offline = useApp(useShallow((state) => everyMachine(state).filter((node) => nodeOffline(state, node))))
  const targets = useApp(useShallow((state) => everyMachine(state).filter((node) => !picks.every((pick) => pick.node === node))))
  const [probes, setProbes] = useState<Record<string, Probe>>({})
  const [target, setTarget] = useState<NodeId | null>(request.to ?? null)
  const [names, setNames] = useState<Record<string, string>>({})
  const [starting, setStarting] = useState(false)
  const [refusal, setRefusal] = useState<ComputerRefusal | null>(null)
  const [stale, setStale] = useState(false)
  const probe = useCallback(async (node: NodeId) => {
    setProbes((current) => ({ ...current, [node]: { state: "loading" } }))
    const answer = await plan({ items: picks, to: node, mode })
    setProbes((current) => ({ ...current, [node]: isComputerRefusal(answer) ? { state: "failed", refusal: answer } : { state: "ready", reviewed: answer } }))
  }, [plan, picks, mode])
  const targetKey = targets.join(" ")
  const offlineKey = offline.join(" ")
  useEffect(() => {
    const away = new Set(offlineKey.split(" "))
    for (const node of targetKey.split(" ").filter(Boolean) as NodeId[]) {
      if (away.has(node)) setProbes((current) => ({ ...current, [node]: { state: "offline" } }))
      else void probe(node)
    }
  }, [probe, targetKey, offlineKey])
  const usable = targets.filter((node) => probes[node]?.state === "ready" && probeProblem(probes[node]) === null)
  const settled = targets.every((node) => probes[node] !== undefined && probes[node].state !== "loading")
  useEffect(() => {
    if (target === null && settled && usable.length === 1 && targets.length === 1) setTarget(usable[0]!)
  }, [target, settled, usable, targets.length])
  const shown = target === null ? undefined : probes[target]
  const reviewed = shown?.state === "ready" ? shown.reviewed : null
  const machine = target === null ? null : name(target)
  const reviewAgain = async () => {
    if (target === null) return
    setStale(false)
    setRefusal(null)
    await probe(target)
  }
  const submit = async () => {
    if (target === null || reviewed === null) return
    setStarting(true)
    setRefusal(null)
    const answer = await start({ items: picks, to: target, mode }, reviewed, renames(reviewed.plan, names))
    setStarting(false)
    if (!isComputerRefusal(answer)) {
      started()
      close()
    } else if (answer.error === PLAN_CHANGED) setStale(true)
    else setRefusal(answer)
  }
  const problems = reviewed && machine ? nameProblems(reviewed.plan, names) : new Map<string, string>()
  const ready = reviewed !== null && unusable(reviewed.plan) === null && problems.size === 0 && !stale && !starting
  return (
    <Sheet open onOpenChange={(next) => { if (!next) close() }}>
      <SheetContent className="gap-0 pt-[env(safe-area-inset-top)] data-[side=right]:w-full data-[side=right]:sm:max-w-lg" data-testid="transfer-sheet" data-mode={mode}>
        <SheetHeader className="border-b">
          <SheetTitle>{dialogTitle(mode, machine)}</SheetTitle>
          <SheetDescription>{target === null ? DETAIL[mode] : mode === "move" && reviewed && reviewed.plan.items.length > 0 ? MOVES_REMOVE : DETAIL[mode]}</SheetDescription>
        </SheetHeader>
        <SheetBody className="flex flex-col gap-4 py-4 [--sticky-inset:-1rem]">
          {target === null ? (
            <MachinePicker targets={targets} probes={probes} name={name} pick={setTarget} />
          ) : shown === undefined || shown.state === "loading" ? (
            <p role="status" className="text-sm text-muted-foreground">{REVIEWING}</p>
          ) : reviewed === null || machine === null ? (
            <Notice tone="danger" role="alert" data-testid="transfer-refused"><ServerText message={probeProblem(shown) ?? ""} /></Notice>
          ) : (
            <Review plan={reviewed.plan} machine={machine} name={name} names={names} problems={problems} rename={(id, value) => setNames((current) => ({ ...current, [id]: value }))} disabled={starting} />
          )}
          {stale && (
            <Notice tone="warning" role="alert" action={<Button size="sm" variant="outline" className={TALL} onClick={() => void reviewAgain()} data-testid="transfer-review-again">{REVIEW_AGAIN}</Button>} data-testid="transfer-stale">
              {CHANGED_SINCE}
            </Notice>
          )}
          {refusal && <Notice tone="danger" role="alert" data-testid="transfer-start-refused"><ServerText message={sentence(refusal.error)} /></Notice>}
        </SheetBody>
        <SheetFooter className="border-t bg-muted/50 pb-[max(1rem,env(safe-area-inset-bottom))]">
          {reviewed && machine && <p className="text-xs" data-testid="transfer-space">{spaceText(reviewed.plan, machine)}</p>}
          <div className="grid grid-cols-2 gap-2 sm:flex sm:justify-end">
            {target !== null && targets.length > 1 ? (
              <Button type="button" variant="outline" className={TALL} disabled={starting} onClick={() => { setTarget(null); setStale(false); setRefusal(null) }} data-testid="transfer-back">{BACK}</Button>
            ) : (
              <Button type="button" variant="outline" className={TALL} onClick={close}>{CANCEL}</Button>
            )}
            {target !== null && (
              <Button type="button" className={`${TALL} max-sm:col-span-2 max-sm:row-start-1`} disabled={!ready} aria-busy={starting} onClick={() => void submit()} data-testid="transfer-start">
                {starting ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : mode === "move" ? <ArrowRightLeftIcon aria-hidden /> : <CopyIcon aria-hidden />}
                {reviewed && machine ? startLabel(reviewed.plan, machine) : dialogTitle(mode, machine)}
              </Button>
            )}
          </div>
        </SheetFooter>
      </SheetContent>
    </Sheet>
  )
}

/** The names that cannot be used, by the ID of what they name: invalid ones, and any two the same. */
function nameProblems(plan: TransferPlan, names: Readonly<Record<string, string>>): Map<string, string> {
  const final = [
    ...plan.items.map((item) => [item.id, names[item.id] ?? item.proposed_name] as const),
    ...plan.mirrors.filter((mirror) => !mirror.existing).map((mirror) => [mirror.template, names[mirror.template] ?? mirror.name] as const),
  ]
  const problems = new Map<string, string>()
  for (const [id, value] of final) {
    const problem = nameProblem(value) ?? (final.filter(([, other]) => other === value).length > 1 ? SAME_NAME : null)
    if (problem) problems.set(id, problem)
  }
  return problems
}

function MachinePicker({ targets, probes, name, pick }: { targets: NodeId[]; probes: Record<string, Probe>; name: (node: string) => string; pick: (node: NodeId) => void }) {
  if (targets.length === 0) return <Notice tone="info" data-testid="transfer-no-machine">{NO_OTHER_MACHINE}</Notice>
  const loading = targets.some((node) => probes[node] === undefined || probes[node].state === "loading")
  return (
    <section aria-label={CHOOSE_MACHINE} className="flex flex-col gap-2">
      <h3 className="text-sm font-medium">{CHOOSE_MACHINE}</h3>
      {loading && <p role="status" className="text-xs text-muted-foreground">{READING_MACHINES}</p>}
      <ul className="flex flex-col gap-2">
        {targets.map((node) => {
          const probe = probes[node]
          const problem = probeProblem(probe)
          const facts = probe?.state === "ready" ? machineFacts(probe.reviewed.plan) : null
          const disabled = probe?.state !== "ready" || problem !== null
          return (
            <li key={node}>
              <button
                type="button"
                disabled={disabled}
                onClick={() => pick(node)}
                className="flex w-full min-w-0 items-center gap-3 rounded-lg border bg-card p-3 text-left outline-none hover:bg-accent/40 focus-visible:ring-3 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-60 disabled:hover:bg-card"
                data-testid="transfer-machine"
                data-node={node}
                data-usable={!disabled}
              >
                <MachineMark node={node} className="size-4 shrink-0" />
                <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                  <span className="flex flex-wrap items-center gap-2 font-medium break-all">
                    {name(node)}
                    {probe?.state === "offline" && <StatusPill size="sm" tone="warn" label={OFFLINE} />}
                    {probe?.state === "loading" && <LoaderCircleIcon aria-hidden className="size-3.5 animate-spin text-muted-foreground motion-reduce:animate-none" />}
                  </span>
                  {facts && <span className="text-xs text-muted-foreground tabular-nums">{facts}</span>}
                  {problem && probe?.state !== "offline" && <span className="text-xs text-muted-foreground" data-testid="transfer-machine-reason">{problem}</span>}
                </span>
                {!disabled && <ChevronRightIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />}
              </button>
            </li>
          )
        })}
      </ul>
    </section>
  )
}

function Group({ title, count, children, testId }: { title: string; count: number; children: ReactNode; testId: string }) {
  const id = useId()
  if (count === 0) return null
  return (
    <section aria-labelledby={id} className="flex flex-col gap-1" data-testid={testId}>
      <Sticky className="-mx-4 -mt-1 -mb-1.25 px-4 py-1"><h3 id={id} className="text-sm font-medium">{title} <span className="font-normal text-muted-foreground tabular-nums">({count})</span></h3></Sticky>
      <ul className="flex flex-col divide-y">{children}</ul>
    </section>
  )
}

interface ReviewProps {
  plan: TransferPlan
  machine: string
  name: (node: string) => string
  names: Readonly<Record<string, string>>
  problems: ReadonlyMap<string, string>
  rename: (id: string, value: string) => void
  disabled: boolean
}

/** What the plan does, by kind: the computers and what each goes through, the templates chosen, the mirrors their
 * linked computers need first, and what it leaves out and why. */
function Review({ plan, machine, name, names, problems, rename, disabled }: ReviewProps) {
  const chosen = chosenMirrors(plan)
  const forks = plannedForks(plan)
  const computers = plannedComputers(plan)
  const needed = plan.mirrors.filter((mirror) => !mirror.explicit)
  const field = { machine, names, problems, rename, disabled }
  return (
    <>
      {unusable(plan) !== null && <Notice tone="warning" data-testid="transfer-nothing">{unusable(plan)}</Notice>}
      <Group title={COMPUTERS} count={computers.length} testId="transfer-computers">
        {computers.map((item) => <ComputerRow key={item.id} item={item} mode={plan.mode} from={name(item.node)} field={field} />)}
      </Group>
      <Group title={TEMPLATES} count={chosen.length + forks.length} testId="transfer-templates">
        {chosen.map((mirror) => <MirrorRow key={mirror.template} mirror={mirror} note={MIRROR_NOTE} from={name(mirror.home)} field={field} />)}
        {forks.map((item) => <ComputerRow key={item.id} item={item} mode={plan.mode} from={name(item.node)} field={field} note={FORK_NOTE} />)}
      </Group>
      <Group title={INSTALLED_FIRST} count={needed.length} testId="transfer-dependencies">
        {needed.map((mirror) => <MirrorRow key={mirror.template} mirror={mirror} note={DEPENDENCY_NOTE} from={name(mirror.home)} field={field} />)}
      </Group>
      <Group title={WILL_SKIP} count={plan.skipped.length} testId="transfer-skipped">
        {plan.skipped.map((skip) => (
          <li key={`${skip.node}/${skip.id}`} className="flex flex-col gap-0.5 py-2" data-testid="transfer-skip" data-computer={skip.name}>
            <span className="flex flex-wrap items-center gap-x-2"><span className="font-medium break-all">{skip.name}</span><span className="text-xs text-muted-foreground">{name(skip.node)}</span></span>
            <span className="text-xs text-muted-foreground"><ServerText message={sentence(skip.reason)} /></span>
          </li>
        ))}
      </Group>
    </>
  )
}

interface NameFieldProps {
  machine: string
  names: Readonly<Record<string, string>>
  problems: ReadonlyMap<string, string>
  rename: (id: string, value: string) => void
  disabled: boolean
}

/** The name something gets on the target: a field at once when its own name is taken there, else behind Rename. */
function NameField({ id, original, proposed, field }: { id: string; original: string; proposed: string; field: NameFieldProps }) {
  const inputId = useId()
  const clash = proposed !== original
  const [editing, setEditing] = useState(clash)
  const value = field.names[id] ?? proposed
  const problem = field.problems.get(id)
  if (!editing) {
    return (
      <Button type="button" size="xs" variant="ghost" className={`self-start ${TALL}`} disabled={field.disabled} onClick={() => setEditing(true)} data-testid="transfer-rename">
        <PencilIcon aria-hidden />
        {RENAME}
      </Button>
    )
  }
  return (
    <div className="flex flex-col gap-1">
      <label htmlFor={inputId} className="text-xs text-muted-foreground">{`Name on ${field.machine}`}</label>
      <Input
        id={inputId}
        value={value}
        disabled={field.disabled}
        autoCapitalize="none"
        autoCorrect="off"
        spellCheck={false}
        aria-invalid={problem !== undefined}
        aria-describedby={`${inputId}-hint`}
        onChange={(event) => field.rename(id, event.target.value)}
        className={TALL}
        data-testid="transfer-name"
      />
      <span id={`${inputId}-hint`} className={problem ? "text-xs text-destructive" : "text-xs text-muted-foreground"}>{problem ?? (clash ? taken(original, field.machine) : "")}</span>
    </div>
  )
}

function ComputerRow({ item, mode, from, field, note }: { item: PlannedComputer; mode: TransferMode; from: string; field: NameFieldProps; note?: string }) {
  return (
    <li className="flex flex-col gap-1.5 py-2" data-testid={note ? "transfer-fork" : "transfer-item"} data-computer={item.name} data-route={item.route}>
      <span className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <span className="font-medium break-all">{item.name}</span>
        <span className="text-xs text-muted-foreground">{from}</span>
        {item.running && <StatusPill size="sm" tone="ok" label={RUNNING} />}
      </span>
      <ul className="flex flex-col gap-0.5 text-xs text-muted-foreground">
        {note && <li>{note}</li>}
        {itemNotes(item, mode, field.machine).map((note) => (
          <li key={note} className={note === RELAYED ? "flex items-start gap-1 text-amber-700 dark:text-amber-400" : undefined} data-testid={note === RELAYED ? "transfer-relayed" : undefined}>
            {note === RELAYED && <TriangleAlertIcon aria-hidden className="mt-px size-3.5 shrink-0" />}
            {note}
          </li>
        ))}
      </ul>
      <NameField id={item.id} original={item.name} proposed={item.proposed_name} field={field} />
    </li>
  )
}

function MirrorRow({ mirror, note, from, field }: { mirror: MirrorPlan; note: string; from: string; field: NameFieldProps }) {
  return (
    <li className="flex flex-col gap-1.5 py-2" data-testid="transfer-mirror" data-template={mirror.name} data-explicit={mirror.explicit}>
      <span className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <span className="font-medium break-all">{mirror.name}</span>
        <span className="text-xs text-muted-foreground">{from}</span>
      </span>
      <span className="text-xs text-muted-foreground tabular-nums">{mirrorNotes(mirror)}</span>
      <span className="text-xs text-muted-foreground">{note}</span>
      {!mirror.existing && <NameField id={mirror.template} original={mirror.name} proposed={mirror.name} field={field} />}
    </li>
  )
}
