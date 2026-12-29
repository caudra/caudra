import { useEffect, useId, useState } from "react"
import { LoaderCircleIcon } from "lucide-react"
import { toast } from "sonner"

import type { ComputerRefusal } from "@/computers/api"
import {
  FOLLOWERS_ACROSS, FOLLOWERS_ACROSS_DETAIL, fleetUpdateTitle, planStarts, READING_PLAN, RUNNING, silent, startLabel, STOPPED, STOPPED_FOLLOWER, unavailableText, UPDATE_DETAIL,
  type FleetFollower, type FleetPick, type FleetPlan,
} from "@/computers/updates"
import { isComputerRefusal, useApp } from "@/store"
import { ServerText } from "#web/components/server-text"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { StickyStack } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Dialog, DialogBody, DialogClose, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Label } from "#web/components/ui/label"
import { MachineMark } from "#web/nodes/machine-mark"
import { sentence } from "./parts"
import { useMachineName } from "./held"
import { PlanView } from "./update-dialog"

const TALL = "pointer-coarse:min-h-11"
const CANCEL = "Cancel"
const CLOSE = "Close"

function startedText(machines: readonly string[]): string {
  return `Updating computers on ${machines.join(", ")}. Each machine shows its progress.`
}

type PlanRead = { state: "loading" } | { state: "ready"; plan: FleetPlan } | { state: "failed"; refusal: ComputerRefusal }

/** Updates computers chosen on several machines at once: what each machine updates and skips, and the linked computers
 * on every machine that may restart onto the new versions, none unless chosen. Each machine's job then shows under its
 * heading. */
export function FleetUpdateDialog({ picks, close }: { picks: FleetPick[]; close: () => void }) {
  const plan = useApp((state) => state.planFleetUpdate)
  const start = useApp((state) => state.startFleetUpdate)
  const name = useMachineName()
  const id = useId()
  const [view, setView] = useState<PlanRead>({ state: "loading" })
  const [chosen, setChosen] = useState<ReadonlySet<string>>(new Set())
  const [starting, setStarting] = useState(false)
  const [refused, setRefused] = useState<{ node: string; error: string }[]>([])
  const [refusal, setRefusal] = useState<ComputerRefusal | null>(null)
  useEffect(() => {
    let live = true
    void plan(picks).then((answer) => {
      if (live) setView(isComputerRefusal(answer) ? { state: "failed", refusal: answer } : { state: "ready", plan: answer })
    })
    return () => {
      live = false
    }
  }, [plan, picks])
  const ready = view.state === "ready" ? view.plan : null
  const count = ready?.machines.reduce((sum, machine) => sum + (silent(machine) ? 0 : machine.targets.length), 0) ?? 0
  const key = (follower: FleetFollower) => `${follower.node}/${follower.id}`
  const choose = (follower: FleetFollower, on: boolean) => {
    const next = new Set(chosen)
    if (on) next.add(key(follower))
    else next.delete(key(follower))
    setChosen(next)
  }
  const confirm = async () => {
    if (ready === null) return
    setStarting(true)
    setRefusal(null)
    const restart = ready.followers.filter((follower) => chosen.has(key(follower)))
    const answer = await start(picks, restart.length > 0 ? restart : null)
    setStarting(false)
    if (isComputerRefusal(answer)) {
      setRefusal(answer)
      return
    }
    const started = ready.machines.filter((machine) => !silent(machine) && !answer.some((failed) => failed.node === machine.node)).map((machine) => name(machine.node))
    if (started.length > 0) toast.success(startedText(started))
    if (answer.length === 0) close()
    else setRefused(answer)
  }
  return (
    <Dialog open onOpenChange={(open) => { if (!open) close() }}>
      <DialogContent className="sm:max-w-lg max-sm:h-[calc(100dvh-2rem)]" data-testid="computer-fleet-update-dialog">
        <DialogHeader>
          <DialogTitle>{fleetUpdateTitle(new Set(picks.map((pick) => pick.node)).size)}</DialogTitle>
          <DialogDescription>{UPDATE_DETAIL}</DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-4">
          {view.state === "loading" && <p role="status" className="text-sm text-muted-foreground">{READING_PLAN}</p>}
          {view.state === "failed" && <Notice tone="danger" role="alert"><ServerText message={sentence(view.refusal.error)} /></Notice>}
          {ready?.machines.map((machine) => (
            <section key={machine.node} aria-label={name(machine.node)} className="flex flex-col gap-2" data-testid="computer-fleet-update-machine" data-node={machine.node}>
              <StickyStack
                className="-mx-4 -mt-0.5 -mb-1.25 px-4 pt-0.5 pb-1"
                header={<h3 className="flex items-center gap-1.5 text-sm font-medium"><MachineMark node={machine.node} className="size-3.5" />{name(machine.node)}</h3>}
              >
                {silent(machine) ? <Notice tone="danger"><ServerText message={sentence(machine.error)} /></Notice> : <PlanView plan={machine} />}
              </StickyStack>
            </section>
          ))}
          {ready && ready.followers.length > 0 && (
            <section aria-labelledby={id} className="flex flex-col gap-2 rounded-lg border p-3" data-testid="computer-fleet-update-followers">
              <h3 id={id} className="text-sm font-medium">{FOLLOWERS_ACROSS}</h3>
              <p className="text-xs text-muted-foreground">{FOLLOWERS_ACROSS_DETAIL}</p>
              <ul className="flex flex-col gap-2">
                {ready.followers.map((follower) => {
                  const box = `${id}-${key(follower)}`
                  return (
                    <li key={key(follower)} className="flex items-start gap-3" data-testid="computer-fleet-update-follower" data-computer={follower.name} data-node={follower.node}>
                      <Checkbox id={box} checked={chosen.has(key(follower))} disabled={!follower.running || starting} onCheckedChange={(checked) => choose(follower, checked === true)} className="mt-0.5 pointer-coarse:size-5" />
                      <div className="flex min-w-0 flex-1 flex-col gap-0.5">
                        <span className="flex flex-wrap items-center gap-2">
                          <Label htmlFor={box} className="font-medium break-all">{follower.name}</Label>
                          <span className="text-xs text-muted-foreground">{name(follower.node)}</span>
                          <StatusPill size="sm" tone={follower.running ? "ok" : "muted"} label={follower.running ? RUNNING : STOPPED} />
                        </span>
                        {!follower.running && <span className="text-xs text-muted-foreground">{STOPPED_FOLLOWER}</span>}
                      </div>
                    </li>
                  )
                })}
              </ul>
            </section>
          )}
          {ready?.unavailable.map((machine) => <Notice key={machine.node} tone="warning" data-testid="computer-fleet-update-unavailable">{unavailableText(name(machine.node), machine.error)}</Notice>)}
          {refused.map((machine) => <Notice key={machine.node} tone="danger" role="alert" data-testid="computer-fleet-update-refused">{`${name(machine.node)}: ${machine.error}`}</Notice>)}
          {refusal && <Notice tone="danger" role="alert"><ServerText message={sentence(refusal.error)} /></Notice>}
        </DialogBody>
        <DialogFooter>
          <DialogClose asChild><Button variant="outline" className={TALL}>{refused.length > 0 ? CLOSE : CANCEL}</Button></DialogClose>
          {refused.length === 0 && (
            <Button className={TALL} disabled={ready === null || !ready.machines.some((machine) => !silent(machine) && planStarts(machine)) || starting} aria-busy={starting} onClick={() => void confirm()} data-testid="computer-fleet-update-start">
              {starting && <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
              {startLabel(count)}
            </Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
