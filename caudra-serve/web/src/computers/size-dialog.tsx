import { useEffect, useId, useMemo, useState, type FormEvent } from "react"
import { LoaderCircleIcon, MinusIcon, PlusIcon } from "lucide-react"
import { toast } from "sonner"

import { OUTDATED, SIZE_FIELDS, type Computer, type ComputerRefusal, type ComputerSize, type ResizePolicy, type SizeChange, type SizeField, type SizeInterrupts, type SizePlan } from "@/computers/api"
import {
  ADD_DISK,
  CHANGED_WHILE_RESTARTING,
  DISCARD,
  DISCARD_DETAIL,
  DISCARD_TITLE,
  DISK_GROWTH_FINAL,
  DISK_ONLY_GROWS,
  DOUBLE_DISK,
  GROWING_DISK,
  HIDE_LOGS,
  RELOAD,
  RESTART_CONFIRM,
  RESTART_FAILED,
  RESTARTING,
  REVIEW,
  SAVE_AND_RESTART,
  SAVING,
  SHOW_LOGS,
  SIZE_DETAIL,
  SIZE_LABELS,
  SIZE_UNITS,
  START,
  UNTITLED_SESSION,
  blockedText,
  changeSizeTitle,
  changedElsewhereText,
  diffLines,
  draftOf,
  grownDisk,
  interruptsLead,
  isEmptyChange,
  machineWarnings,
  offlineDraft,
  rebasedDraft,
  resizedText,
  restartTitle,
  rolledBackText,
  savedSize,
  sizeActions,
  sizeEdit,
  stepped,
  updateCaudraOn,
  yoursText,
  type SizeDraft,
} from "@/computers/size"
import { kindOf } from "@/computers/templates"
import { isUp, quoted } from "@/computers/text"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { isComputerRefusal, machineLabel, nodeComputers, nodeOffline, useApp } from "@/store"
import { ServerText } from "#web/components/server-text"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { MachineMark } from "#web/nodes/machine-mark"
import { useOpenSession } from "#web/router"
import { CANCEL } from "./create-dialog"
import { ComputerLogs, MemoryNotice, sentence } from "./parts"

/** How long the fields rest before the machine plans the change. */
const PLAN_AFTER_MS = 300
const THIS_MACHINE = "This machine"
const REASON_CHANGED = "changed"
const REASON_ROLLED_BACK = "rolled_back"
const REASON_RESTART_FAILED = "restart_failed"
const REASON_CHANGED_WHILE_RESTARTING = "changed_while_restarting"

/** The size a change is made from, and its revision, which the machine refuses once another change came first. */
interface Base {
  size: ComputerSize
  revision: number
}

/** Why the last change did not go through as asked. */
type Outcome =
  | { kind: "changed"; theirs: Base }
  | { kind: "rolled_back"; size: ComputerSize; diskGrown: boolean }
  | { kind: "restart_failed"; error: string }
  | { kind: "changed_while_restarting" }
  | { kind: "refused"; refusal: ComputerRefusal }

function baseOf(computer: Computer): Base {
  return { size: savedSize(computer), revision: computer.revision }
}

/** Changes the size of computer `name` on `node`, as it stands while the dialog is open. Closes once it is removed. */
export function ChangeSizeDialog({ node, name, close }: { node: NodeId; name: string; close: () => void }) {
  const computer = useApp((state) => nodeComputers(state, node).listing?.find((listed) => listed.name === name))
  useEffect(() => {
    if (computer === undefined) close()
  }, [computer, close])
  return computer ? <SizeDialog node={node} computer={computer} close={close} /> : null
}

/** One field of the size: − and + beside what was typed, its unit inside it. */
function SizeInput({ id, field, draft, base, disabled, problem, onChange, autoFocus }: { id: string; field: SizeField; draft: SizeDraft; base: ComputerSize; disabled: boolean; problem: string | undefined; onChange: (draft: SizeDraft) => void; autoFocus?: boolean }) {
  const inputId = `${id}-${field}`
  const disk = field === "disk_gib"
  const atFloor = disk && Number(draft.disk_gib) <= base.disk_gib
  const grown = disk && draft.disk_gib.trim() !== String(base.disk_gib) && problem === undefined
  const described = [problem && `${inputId}-problem`, disk && `${inputId}-hint`, grown && `${inputId}-final`].filter(Boolean).join(" ") || undefined
  const step = (steps: number) => onChange(stepped(draft, field, steps, base))
  return (
    <div className="flex min-w-0 flex-col gap-1 text-sm">
      <label htmlFor={inputId} className="font-medium">{SIZE_LABELS[field]}</label>
      <div className="flex items-center gap-1">
        <Button
          type="button"
          size="icon-sm"
          variant="outline"
          className="shrink-0 pointer-coarse:size-11"
          disabled={disabled}
          aria-disabled={atFloor || undefined}
          aria-label={`Less ${SIZE_LABELS[field].toLowerCase()}`}
          aria-describedby={disk ? `${inputId}-hint` : undefined}
          onClick={() => !atFloor && step(-1)}
          data-testid={`computer-size-${field}-less`}
        >
          <MinusIcon />
        </Button>
        <div className="relative min-w-0 flex-1">
          <Input
            id={inputId}
            inputMode={field === "memory_mib" ? "decimal" : "numeric"}
            autoFocus={autoFocus}
            value={draft[field]}
            disabled={disabled}
            aria-invalid={problem !== undefined}
            aria-describedby={described}
            onChange={(event) => onChange({ ...draft, [field]: event.target.value })}
            className="pr-12 tabular-nums pointer-coarse:min-h-11"
            data-testid={`computer-size-${field}`}
          />
          <span aria-hidden className="pointer-events-none absolute inset-y-0 right-2 flex items-center text-xs text-muted-foreground">{SIZE_UNITS[field]}</span>
        </div>
        <Button type="button" size="icon-sm" variant="outline" className="shrink-0 pointer-coarse:size-11" disabled={disabled} aria-label={`More ${SIZE_LABELS[field].toLowerCase()}`} onClick={() => step(1)} data-testid={`computer-size-${field}-more`}>
          <PlusIcon />
        </Button>
      </div>
      {disk && (
        <div className="flex flex-wrap gap-1">
          <Button type="button" size="xs" variant="secondary" className="pointer-coarse:min-h-11" disabled={disabled} onClick={() => onChange(grownDisk(draft, base, false))} data-testid="computer-size-disk-add">{ADD_DISK}</Button>
          <Button type="button" size="xs" variant="secondary" className="pointer-coarse:min-h-11" disabled={disabled} onClick={() => onChange(grownDisk(draft, base, true))} data-testid="computer-size-disk-double">{DOUBLE_DISK}</Button>
        </div>
      )}
      {problem && <span id={`${inputId}-problem`} className="text-xs text-destructive" data-testid={`computer-size-${field}-problem`}>{problem}</span>}
      {disk && <span id={`${inputId}-hint`} className="text-xs text-muted-foreground">{DISK_ONLY_GROWS}</span>}
      {grown && <span id={`${inputId}-final`} className="text-xs text-amber-700 dark:text-amber-400" data-testid="computer-size-disk-final">{DISK_GROWTH_FINAL}</span>}
    </div>
  )
}

/** What a restart interrupts, linking the agent's session on this server. */
function Interrupts({ node, interrupts, leave }: { node: NodeId; interrupts: SizeInterrupts | null; leave: () => void }) {
  const openSession = useOpenSession()
  if (interrupts === null) return interruptsLead({ terminals: 0, desktop: false, session: null })
  const { session } = interrupts
  const title = quoted(session?.title ?? UNTITLED_SESSION)
  return (
    <>
      {interruptsLead(interrupts)}
      {session && " "}
      {session && node === SELF_NODE && (
        <Button type="button" variant="link" size="xs" className="h-auto p-0 align-baseline" onClick={() => { leave(); openSession(session.id) }}>{title}</Button>
      )}
      {session && node !== SELF_NODE && title}
      {session && "."}
    </>
  )
}

function SizeDialog({ node, computer, close }: { node: NodeId; computer: Computer; close: () => void }) {
  const id = useId()
  const offline = useApp((state) => nodeOffline(state, node))
  const machine = useApp((state) => machineLabel(state, node)) ?? THIS_MACHINE
  const plan = useApp((state) => state.planComputerSize)
  const resize = useApp((state) => state.resizeComputer)
  const start = useApp((state) => state.startComputer)
  const api = useApp((state) => state.computersApi)
  const [base, setBase] = useState(() => baseOf(computer))
  const [draft, setDraft] = useState(() => draftOf(savedSize(computer)))
  const [limits, setLimits] = useState<ComputerSize | null>(null)
  const [planned, setPlanned] = useState<{ key: string; plan: SizePlan } | null>(null)
  const [planRefusal, setPlanRefusal] = useState<ComputerRefusal | null>(null)
  const [busy, setBusy] = useState<ResizePolicy | null>(null)
  const [outcome, setOutcome] = useState<Outcome | null>(null)
  const [asking, setAsking] = useState<"restart" | "discard" | null>(null)
  const [logs, setLogs] = useState(false)
  const running = isUp(computer)
  const { change, problems } = useMemo(() => sizeEdit(draft, base.size, limits), [draft, base.size, limits])
  const key = JSON.stringify(change)
  const empty = isEmptyChange(change)
  const valid = Object.keys(problems).length === 0
  const blocked = blockedText(computer.state)
  const outdated = computer.capabilities.resize === false || planRefusal?.reason === OUTDATED || (outcome?.kind === "refused" && outcome.refusal.reason === OUTDATED)

  useEffect(() => {
    if (empty || !valid || offline || blocked !== null) return
    let current = true
    const timer = setTimeout(() => {
      void plan(node, computer.name, computer.id, change).then((answer) => {
        if (!current) return
        if (isComputerRefusal(answer)) {
          setPlanRefusal(answer)
          return
        }
        setPlanRefusal(null)
        setLimits((known) => known ?? answer.limits)
        setPlanned({ key, plan: answer })
      })
    }, PLAN_AFTER_MS)
    return () => {
      current = false
      clearTimeout(timer)
    }
  }, [plan, node, computer.name, computer.id, change, key, empty, valid, offline, blocked, running, computer.revision])

  const shown = planned?.key === key && planned.plan.running === running && planned.plan.revision === base.revision && planRefusal === null ? planned.plan : null
  const actions = sizeActions(running, shown, kindOf(computer))
  const lines = diffLines(base.size, change, shown)
  const warnings = shown ? machineWarnings(machine, shown, { ...base.size, ...change }) : []
  const conflicts = shown?.conflicts ?? []
  const theirs = outcome?.kind === "changed" ? outcome.theirs : busy === null && computer.revision > base.revision ? baseOf(computer) : null
  const reviewing = theirs !== null
  const editable = busy === null && !offline && !outdated
  const ready = editable && !empty && valid && blocked === null && shown !== null && conflicts.length === 0 && !reviewing && actions.unavailable === undefined
  const dirty = !empty || !valid

  const leave = () => {
    if (busy !== null) return
    if (dirty) setAsking("discard")
    else close()
  }

  const submit = async (policy: ResizePolicy) => {
    if (!ready) return
    const asked: SizeChange = change
    const wasRunning = running
    setBusy(policy)
    setOutcome(null)
    setLogs(false)
    const answer = await resize(node, computer.name, { id: computer.id, revision: base.revision, change: asked, policy })
    if (!isComputerRefusal(answer)) {
      setBusy(null)
      toast.success(resizedText(answer, asked, policy, wasRunning))
      close()
      return
    }
    const now = await api(node).list().then((listing) => listing.find((listed) => listed.id === computer.id), () => undefined)
    setBusy(null)
    if (now && answer.reason !== REASON_CHANGED) {
      setBase(baseOf(now))
    }
    switch (answer.reason) {
      case REASON_CHANGED:
        setOutcome({ kind: "changed", theirs: baseOf(now ?? computer) })
        break
      case REASON_ROLLED_BACK:
        setOutcome({ kind: "rolled_back", size: now ? { cpus: now.cpus, memory_mib: now.memory_mib, disk_gib: now.disk_gib } : base.size, diskGrown: asked.disk_gib !== undefined })
        break
      case REASON_RESTART_FAILED:
        setOutcome({ kind: "restart_failed", error: answer.error })
        break
      case REASON_CHANGED_WHILE_RESTARTING:
        setOutcome({ kind: "changed_while_restarting" })
        break
      default:
        setOutcome({ kind: "refused", refusal: answer })
    }
  }

  /** Moves the fields the person edited onto the size the machine has now. */
  const review = () => {
    const latest = theirs ?? baseOf(computer)
    setDraft(rebasedDraft(draft, base.size, latest.size))
    setBase(latest)
    setOutcome(null)
  }

  const onSubmit = (event: FormEvent) => {
    event.preventDefault()
    void submit(actions.primary.policy)
  }

  const working = busy === "restart" ? RESTARTING : change.disk_gib !== undefined ? GROWING_DISK : SAVING
  const showLogs = (
    <Button type="button" size="xs" variant="outline" className="pointer-coarse:min-h-11" onClick={() => setLogs((shownLogs) => !shownLogs)} data-testid="computer-size-logs">
      {logs ? HIDE_LOGS : SHOW_LOGS}
    </Button>
  )

  return (
    <>
      <Dialog open onOpenChange={(open) => { if (!open) leave() }}>
        <DialogContent className="sm:max-w-xl" data-testid="computer-size-dialog">
          <DialogHeader>
            <DialogTitle>{changeSizeTitle(computer.name)}</DialogTitle>
            <DialogDescription className="flex flex-wrap items-center gap-x-1">
              <MachineMark node={node} className="size-3.5" />
              <span>{machine}</span>
              <span aria-hidden>·</span>
              <span>{SIZE_DETAIL}</span>
            </DialogDescription>
          </DialogHeader>
          <DialogForm onSubmit={onSubmit} noValidate>
            <DialogBody className="flex flex-col gap-3">
              {offline && <Notice tone="warning" data-testid="computer-size-offline">{offlineDraft(machine)}</Notice>}
              {outdated && <Notice tone="warning" data-testid="computer-size-outdated">{updateCaudraOn(machine)}</Notice>}
              {blocked && !offline && <Notice tone="warning" role="status" data-testid="computer-size-blocked">{blocked}</Notice>}
              {theirs && (
                <Notice tone="warning" role="alert" action={<Button type="button" size="xs" variant="outline" className="pointer-coarse:min-h-11" onClick={review} data-testid="computer-size-review">{REVIEW}</Button>} data-testid="computer-size-changed">
                  <span>{changedElsewhereText(base.size, theirs.size)}</span>
                  <span>{yoursText(base.size, change)}</span>
                </Notice>
              )}
              {outcome?.kind === "rolled_back" && (
                <Notice tone="warning" role="alert" action={showLogs} data-testid="computer-size-rolled-back">{rolledBackText(outcome.size, outcome.diskGrown)}</Notice>
              )}
              {outcome?.kind === "restart_failed" && (
                <Notice
                  tone="danger"
                  role="alert"
                  action={
                    <>
                      <Button type="button" size="xs" variant="outline" className="pointer-coarse:min-h-11" onClick={() => void start(node, computer.name).then((refusal) => refusal === null && setOutcome(null))} data-testid="computer-size-start">{START}</Button>
                      {showLogs}
                    </>
                  }
                  data-testid="computer-size-restart-failed"
                >
                  <span>{RESTART_FAILED}</span>
                  <ServerText message={sentence(outcome.error)} />
                </Notice>
              )}
              {outcome?.kind === "changed_while_restarting" && (
                <Notice tone="warning" role="alert" action={<Button type="button" size="xs" variant="outline" className="pointer-coarse:min-h-11" onClick={review}>{RELOAD}</Button>} data-testid="computer-size-changed-while-restarting">{CHANGED_WHILE_RESTARTING}</Notice>
              )}
              {outcome?.kind === "refused" && !outdated && <Notice tone="danger" role="alert" data-testid="computer-size-refused"><ServerText message={sentence(outcome.refusal.error)} /></Notice>}
              {logs && <ComputerLogs node={node} name={computer.name} />}
              <div className="grid gap-3 sm:grid-cols-3">
                {SIZE_FIELDS.map((field, index) => (
                  <SizeInput key={field} id={id} field={field} draft={draft} base={base.size} disabled={!editable} problem={problems[field]} onChange={setDraft} autoFocus={index === 0} />
                ))}
              </div>
              {lines.length > 0 && (
                <ul aria-label="Changes" className="flex flex-col gap-x-3 gap-y-0.5 text-xs tabular-nums sm:flex-row sm:flex-wrap" data-testid="computer-size-diff">
                  {lines.map((line) => <li key={line}>{line}</li>)}
                </ul>
              )}
              {conflicts.map((conflict) => <Notice key={conflict} tone="danger" data-testid="computer-size-conflict"><ServerText message={sentence(conflict)} /></Notice>)}
              {actions.unavailable && <Notice tone="warning" data-testid="computer-size-live-only">{actions.unavailable}</Notice>}
              <MemoryNotice recommendedMib={computer.capabilities.recommended_memory_mib} memoryMib={problems.memory_mib ? null : (change.memory_mib ?? base.size.memory_mib)} />
              {warnings.map((warning) => <Notice key={warning} tone="warning" data-testid="computer-size-machine">{warning}</Notice>)}
              {planRefusal && !outdated && <Notice tone="danger" role="alert"><ServerText message={sentence(planRefusal.error)} /></Notice>}
            </DialogBody>
            <DialogFooter>
              <Button type="button" variant="outline" disabled={busy !== null} onClick={leave} className="pointer-coarse:min-h-11">{CANCEL}</Button>
              {running && actions.restart && (
                <Button type="button" variant="outline" disabled={!ready} onClick={() => setAsking("restart")} className="pointer-coarse:min-h-11" data-testid="computer-size-restart">
                  {busy === "restart" && <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
                  {busy === "restart" ? working : SAVE_AND_RESTART}
                </Button>
              )}
              <Button type="submit" disabled={!ready} aria-busy={busy !== null && busy !== "restart"} className="pointer-coarse:min-h-11" data-testid="computer-size-save">
                {busy !== null && busy !== "restart" && <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
                {busy !== null && busy !== "restart" ? working : actions.primary.label}
              </Button>
            </DialogFooter>
          </DialogForm>
        </DialogContent>
      </Dialog>
      <ConfirmAction
        title={restartTitle(computer.name)}
        detail={<Interrupts node={node} interrupts={shown?.interrupts ?? null} leave={close} />}
        confirm={RESTART_CONFIRM}
        destructive={false}
        open={asking === "restart"}
        onOpenChange={(open) => setAsking(open ? "restart" : null)}
        onConfirm={() => void submit("restart")}
        testId="computer-size-restart-confirm"
      />
      <ConfirmAction
        title={DISCARD_TITLE}
        detail={DISCARD_DETAIL}
        confirm={DISCARD}
        open={asking === "discard"}
        onOpenChange={(open) => setAsking(open ? "discard" : null)}
        onConfirm={close}
        testId="computer-size-discard"
      />
    </>
  )
}
