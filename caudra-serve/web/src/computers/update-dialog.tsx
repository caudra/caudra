import { useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode } from "react"
import { ChevronRightIcon, LoaderCircleIcon, RotateCcwIcon } from "lucide-react"
import { cn } from "cn"

import type { ComputerRefusal } from "@/computers/api"
import {
  CANCEL_UPDATE, DISMISS, DONE, HIDE, HIDE_LOG, jobBanner, LOG_CUT, LOG_EMPTY, LOG_FAILED, logLabel, nodeNote, nodeResultText, NODES, NODES_DETAIL, NOTHING_TO_UPDATE, PHASE_LABELS, planStarts, planSummary, READING_PLAN, RESTART_DETAIL, RESTART_SELECTED, restartable,
  RESTARTED, restartLabel, restartTargets, resultText, RUNNING, SHOW, SHOW_LOG, startLabel, STOPPED, STOPPED_FOLLOWER, targetNotes, TEMPLATE, UPDATE_DETAIL, updateTitle,
  WAITING, WILL_SKIP, WILL_UPDATE, followersTitle, type RestartResult, type UpdateItem, type UpdateJob, type UpdatePlan, type UpdateSkip,
} from "@/computers/updates"
import { useUpdateLog } from "@/headless/use-update-log"
import type { NodeId } from "@/lib/node"
import { isComputerRefusal, nodeUpdate, useApp, type NodeUpdate } from "@/store"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Dialog, DialogBody, DialogClose, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Label } from "#web/components/ui/label"

const TALL = "pointer-coarse:min-h-11"
const CANCEL = "Cancel"
/** How far above its end a log may be scrolled and still follow new lines. */
const FOLLOW_PX = 24
const EVERY_COMPUTER: UpdateRequest = { names: null }

/** The computers an update asks for: those named, or every computer when `names` is null. */
export interface UpdateRequest {
  names: string[] | null
}

type PlanRead = { state: "loading" } | { state: "ready"; plan: UpdatePlan } | { state: "failed"; refusal: ComputerRefusal }

/** Checks what updating `request` would do and asks before starting, then shows the job as it goes. With no `request`, or
 * while a job runs on `node`, it shows that job. */
export function UpdateDialog({ node, machine, request, close }: { node: NodeId; machine: string | null; request: UpdateRequest | null; close: () => void }) {
  const shown = useApp((state) => nodeUpdate(state, node))
  const [started, setStarted] = useState(request === null || shown?.job.finished === false)
  const dismiss = useApp((state) => state.dismissComputerUpdate)
  const finish = () => {
    dismiss(node)
    close()
  }
  return (
    <Dialog open onOpenChange={(open) => { if (!open) close() }}>
      <DialogContent className="sm:max-w-lg max-sm:h-[calc(100dvh-2rem)]" data-testid="computer-update-dialog">
        <DialogHeader>
          <DialogTitle>{updateTitle(machine)}</DialogTitle>
          <DialogDescription>{UPDATE_DETAIL}</DialogDescription>
        </DialogHeader>
        {started && shown !== null ? (
          <JobView node={node} update={shown} finish={finish} />
        ) : (
          <PlanStep node={node} request={request ?? EVERY_COMPUTER} started={() => setStarted(true)} />
        )}
      </DialogContent>
    </Dialog>
  )
}

function PlanStep({ node, request, started }: { node: NodeId; request: UpdateRequest; started: () => void }) {
  const plan = useApp((state) => state.planComputerUpdate)
  const start = useApp((state) => state.startComputerUpdate)
  const [view, setView] = useState<PlanRead>({ state: "loading" })
  const [starting, setStarting] = useState(false)
  const [refusal, setRefusal] = useState<ComputerRefusal | null>(null)
  useEffect(() => {
    let live = true
    void plan(node, request.names).then((answer) => {
      if (live) setView(isComputerRefusal(answer) ? { state: "failed", refusal: answer } : { state: "ready", plan: answer })
    })
    return () => {
      live = false
    }
  }, [plan, node, request])
  const confirm = async () => {
    setStarting(true)
    setRefusal(null)
    const answer = await start(node, request.names)
    setStarting(false)
    if (isComputerRefusal(answer)) setRefusal(answer)
    else started()
  }
  const count = view.state === "ready" ? view.plan.targets.length : 0
  return (
    <>
      <DialogBody className="flex flex-col gap-3">
        {view.state === "loading" && <p role="status" className="text-sm text-muted-foreground">{READING_PLAN}</p>}
        {view.state === "failed" && <Notice tone="danger" role="alert">{view.refusal.error}</Notice>}
        {view.state === "ready" && <PlanView plan={view.plan} />}
        {refusal && <Notice tone="danger" role="alert" data-testid="computer-update-refused">{refusal.error}</Notice>}
      </DialogBody>
      <DialogFooter>
        <DialogClose asChild><Button variant="outline" className={TALL}>{CANCEL}</Button></DialogClose>
        <Button className={TALL} disabled={view.state !== "ready" || !planStarts(view.plan) || starting} aria-busy={starting} onClick={() => void confirm()} data-testid="computer-update-start">
          {starting && <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
          {startLabel(count)}
        </Button>
      </DialogFooter>
    </>
  )
}

export function PlanView({ plan }: { plan: UpdatePlan }) {
  return (
    <>
      <p data-testid="computer-update-summary">{planStarts(plan) ? planSummary(plan) : NOTHING_TO_UPDATE}</p>
      {plan.targets.length > 0 && (
        <Group title={WILL_UPDATE} count={plan.targets.length}>
          {plan.targets.map((target) => (
            <li key={target.id} className="flex flex-col gap-0.5 py-2" data-testid="computer-update-target" data-computer={target.name}>
              <span className="flex flex-wrap items-center gap-2">
                <span className="font-medium break-all">{target.name}</span>
                {target.template && <StatusPill size="sm" label={TEMPLATE} />}
              </span>
              {targetNotes(target).map((note) => <span key={note} className="text-xs text-muted-foreground">{note}</span>)}
            </li>
          ))}
        </Group>
      )}
      <Nodes nodes={plan.nodes.map((target) => ({ target, result: null }))} planned />
      <Skipped skipped={plan.skipped} />
    </>
  )
}

function Group({ title, count, children }: { title: string; count: number; children: ReactNode }) {
  const id = useId()
  return (
    <section aria-labelledby={id} className="flex flex-col gap-1">
      <Sticky className="-mx-4 -mt-1 -mb-1.25 px-4 py-1"><h3 id={id} className="text-sm font-medium">{title} ({count})</h3></Sticky>
      <ul className="flex flex-col divide-y">{children}</ul>
    </section>
  )
}

/** Caudra in the computers an update names, apart from their packages: what it would do, then what it came to. */
function Nodes({ nodes, planned }: { nodes: UpdateJob["nodes"]; planned: boolean }) {
  if (nodes.length === 0) return null
  return (
    <Group title={NODES} count={nodes.length}>
      {planned && <li className="pb-1 text-xs text-muted-foreground">{NODES_DETAIL}</li>}
      {nodes.map(({ target, result }) => {
        const outcome = nodeResultText(result)
        const detail = planned ? nodeNote(target) : outcome.detail
        return (
          <li key={target.id} className="flex flex-col gap-0.5 py-2" data-testid="computer-update-node" data-computer={target.name} data-result={result?.result ?? target.build}>
            <span className="flex flex-wrap items-center gap-2">
              <span className="font-medium break-all">{target.name}</span>
              {!planned && <StatusPill size="sm" tone={outcome.tone} label={outcome.label} />}
            </span>
            {detail && <span className={outcome.tone === "error" ? "text-xs break-words text-destructive" : "text-xs text-muted-foreground"}>{detail}</span>}
          </li>
        )
      })}
    </Group>
  )
}

function Skipped({ skipped }: { skipped: UpdateSkip[] }) {
  if (skipped.length === 0) return null
  return (
    <Group title={WILL_SKIP} count={skipped.length}>
      {skipped.map((skip) => (
        <li key={skip.name} className="flex flex-col gap-0.5 py-2" data-testid="computer-update-skipped" data-computer={skip.name}>
          <span className="font-medium break-all">{skip.name}</span>
          <span className="text-xs text-muted-foreground">{skip.reason}</span>
        </li>
      ))}
    </Group>
  )
}

/** The job's items as they go, then what each came to, and a choice of linked computers to restart onto each version
 * it published. */
function JobView({ node, update, finish }: { node: NodeId; update: NodeUpdate; finish: () => void }) {
  const cancel = useApp((state) => state.cancelComputerUpdate)
  const [cancelling, setCancelling] = useState(false)
  const [refusal, setRefusal] = useState<ComputerRefusal | null>(null)
  const { job, error } = update
  const stop = async () => {
    setCancelling(true)
    setRefusal(await cancel(node))
    setCancelling(false)
  }
  return (
    <>
      <DialogBody className="flex flex-col gap-3">
        <p role="status" data-testid="computer-update-status">{jobBanner(job)}</p>
        {error && <Notice tone="warning" role="alert">{error.error}</Notice>}
        {refusal && <Notice tone="danger" role="alert">{refusal.error}</Notice>}
        <ul className="flex flex-col divide-y" aria-label={WILL_UPDATE}>
          {job.items.map((item) => <ItemRow key={`${job.job}:${item.target.id}`} node={node} item={item} logs={job.logs} />)}
        </ul>
        <Nodes nodes={job.nodes} planned={false} />
        <Skipped skipped={job.skipped} />
        {restartable(job).map((item) => <FollowerRestart key={item.target.id} node={node} item={item} />)}
      </DialogBody>
      <DialogFooter>
        {job.finished ? (
          <Button className={TALL} onClick={finish} data-testid="computer-update-done">{DONE}</Button>
        ) : (
          <>
            <Button variant="outline" className={TALL} disabled={cancelling} onClick={() => void stop()} data-testid="computer-update-cancel">{CANCEL_UPDATE}</Button>
            <DialogClose asChild><Button variant="outline" className={TALL} data-testid="computer-update-hide">{HIDE}</Button></DialogClose>
          </>
        )}
      </DialogFooter>
    </>
  )
}

function ItemRow({ node, item, logs }: { node: NodeId; item: UpdateItem; logs: boolean }) {
  const { target, progress, result } = item
  const [open, setOpen] = useState(false)
  const logId = useId()
  const outcome = result && resultText(result)
  return (
    <li className="flex min-w-0 flex-col gap-1 py-2" data-testid="computer-update-item" data-computer={target.name} data-result={result?.result ?? progress?.phase ?? "waiting"}>
      <span className="flex flex-wrap items-center gap-2">
        <span className="font-medium break-all">{target.name}</span>
        {target.template && <StatusPill size="sm" label={TEMPLATE} />}
        {outcome ? (
          <StatusPill size="sm" tone={outcome.tone} label={outcome.label} />
        ) : progress && progress.phase !== "waiting" ? (
          <StatusPill size="sm" tone="busy" icon={LoaderCircleIcon} spin label={PHASE_LABELS[progress.phase]} />
        ) : (
          <StatusPill size="sm" label={WAITING} />
        )}
      </span>
      {outcome?.detail && <p className={outcome.tone === "error" ? "text-xs break-words whitespace-pre-wrap text-destructive" : "text-xs text-muted-foreground"}>{outcome.detail}</p>}
      {item.warning && <p className="text-xs break-words whitespace-pre-line text-amber-700 dark:text-amber-400" data-testid="computer-update-warning">{item.warning}</p>}
      {!result && !open && progress?.line && <p className="truncate font-mono text-xs text-muted-foreground" title={progress.line}>{progress.line}</p>}
      {item.restarted.map((restart) => (
        <p key={restart.name} className={restart.error ? "text-xs text-destructive" : "text-xs text-muted-foreground"}>
          {restart.error ? `${restart.name}: ${restart.error}` : `${RESTARTED}: ${restart.name}`}
        </p>
      ))}
      {logs && progress && (
        <div>
          <Button size="xs" variant="ghost" className={cn("-ml-2", TALL)} aria-expanded={open} aria-controls={logId} onClick={() => setOpen(!open)} data-testid="computer-update-log-toggle">
            <ChevronRightIcon aria-hidden className={cn("transition-transform motion-reduce:transition-none", open && "rotate-90")} />
            {open ? HIDE_LOG : SHOW_LOG}
            <span className="sr-only">{target.name}</span>
          </Button>
        </div>
      )}
      {open && <UpdateLogView id={logId} node={node} item={item} />}
    </li>
  )
}

/** Everything the update of `item` printed. It follows new lines while scrolled to its end. */
function UpdateLogView({ id, node, item }: { id: string; node: NodeId; item: UpdateItem }) {
  const { text, cut, failed } = useUpdateLog(node, item.target.id, item.result === null)
  const box = useRef<HTMLPreElement>(null)
  const following = useRef(true)
  useLayoutEffect(() => {
    if (box.current && following.current) box.current.scrollTop = box.current.scrollHeight
  }, [text])
  return (
    <div id={id} className="flex min-w-0 flex-col gap-1" data-testid="computer-update-log">
      {cut && <p className="text-xs text-muted-foreground">{LOG_CUT}</p>}
      {failed && <p role="status" className="text-xs text-muted-foreground">{LOG_FAILED}</p>}
      {text ? (
        <pre
          ref={box}
          tabIndex={0}
          role="region"
          aria-label={logLabel(item.target.name)}
          onScroll={({ currentTarget: { scrollHeight, scrollTop, clientHeight } }) => {
            following.current = scrollHeight - scrollTop - clientHeight <= FOLLOW_PX
          }}
          className="max-h-64 overflow-auto rounded-lg border bg-muted/40 p-3 font-mono text-xs break-words whitespace-pre-wrap"
          data-testid="computer-update-log-text"
        >
          {text}
        </pre>
      ) : !failed && <p className="text-xs text-muted-foreground">{LOG_EMPTY}</p>}
    </div>
  )
}

/** The linked computers that follow a template the job published, each running one with a box, none chosen at first,
 * and a button that restarts those chosen. Nothing restarts unless asked. */
function FollowerRestart({ node, item }: { node: NodeId; item: UpdateItem }) {
  const restart = useApp((state) => state.restartUpdated)
  const [chosen, setChosen] = useState<ReadonlySet<string>>(new Set())
  const [busy, setBusy] = useState(false)
  const [results, setResults] = useState<Map<string, string | null>>(new Map())
  const [refusal, setRefusal] = useState<ComputerRefusal | null>(null)
  const id = useId()
  const version = item.result?.result === "published" ? item.result.version : 0
  const targets = restartTargets(item.followers, chosen)
  const choose = (follower: string, on: boolean) => {
    const next = new Set(chosen)
    if (on) next.add(follower)
    else next.delete(follower)
    setChosen(next)
  }
  const run = async () => {
    setBusy(true)
    setRefusal(null)
    const answer = await restart(node, targets)
    setBusy(false)
    if (isComputerRefusal(answer)) {
      setRefusal(answer)
      return
    }
    setResults(new Map([...results, ...answer.map((result: RestartResult) => [result.id, result.error] as const)]))
    setChosen(new Set())
  }
  return (
    <section aria-labelledby={id} className="flex flex-col gap-2 rounded-lg border p-3" data-testid="computer-update-followers" data-computer={item.target.name}>
      <h3 id={id} className="text-sm font-medium">{followersTitle(item.target.name, version)}</h3>
      <p className="text-xs text-muted-foreground">{RESTART_DETAIL}</p>
      <ul className="flex flex-col gap-2">
        {item.followers.map((follower) => {
          const box = `${id}-${follower.id}`
          const result = results.get(follower.id)
          return (
            <li key={follower.id} className="flex items-start gap-3" data-testid="computer-update-follower" data-computer={follower.name}>
              <Checkbox id={box} checked={chosen.has(follower.id)} disabled={!follower.running || busy} onCheckedChange={(checked) => choose(follower.id, checked === true)} aria-label={restartLabel(follower.name)} className="mt-0.5 pointer-coarse:size-5" />
              <div className="flex min-w-0 flex-1 flex-col gap-0.5">
                <span className="flex flex-wrap items-center gap-2">
                  <Label htmlFor={box} className="font-medium break-all">{follower.name}</Label>
                  <StatusPill size="sm" tone={follower.running ? "ok" : "muted"} label={follower.running ? RUNNING : STOPPED} />
                  {result === null && <StatusPill size="sm" tone="ok" label={RESTARTED} data-testid="computer-update-restarted" />}
                </span>
                {!follower.running && <span className="text-xs text-muted-foreground">{STOPPED_FOLLOWER}</span>}
                {result && <span className="text-xs text-destructive" data-testid="computer-update-restart-error">{result}</span>}
              </div>
            </li>
          )
        })}
      </ul>
      {refusal && <Notice tone="danger" role="alert">{refusal.error}</Notice>}
      <div>
        <Button size="sm" variant="outline" className={TALL} disabled={targets.length === 0 || busy} aria-busy={busy} onClick={() => void run()} data-testid="computer-update-restart">
          {busy ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : <RotateCcwIcon aria-hidden />}
          {RESTART_SELECTED}
        </Button>
      </div>
    </section>
  )
}

/** A line under a machine's heading while the page shows an update job there and its dialog is closed. */
export function UpdateBanner({ update, show, dismiss }: { update: NodeUpdate; show: () => void; dismiss: () => void }) {
  const { job } = update
  return (
    <Notice
      tone={job.finished && ([...job.items, ...job.nodes].some((item) => item.result?.result === "failed") || job.items.some((item) => item.warning)) ? "warning" : "info"}
      role="status"
      data-testid="computer-update-banner"
      action={
        <>
          <Button size="sm" variant="outline" className={TALL} onClick={show} data-testid="computer-update-show">{SHOW}</Button>
          {job.finished && <Button size="sm" variant="ghost" className={TALL} onClick={dismiss} data-testid="computer-update-dismiss">{DISMISS}</Button>}
        </>
      }
    >
      {jobBanner(job)}
    </Notice>
  )
}
