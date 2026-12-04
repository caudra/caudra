import { useEffect, useId, useRef, useState, type RefObject } from "react"
import { Link } from "@tanstack/react-router"
import { SearchIcon } from "lucide-react"

import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { StickyStack } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Dialog, DialogBody, DialogClose, DialogContent, DialogDescription, DialogFooter, DialogHeader } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Label } from "#web/components/ui/label"
import { DialogHelpTitle } from "#web/docs/help-button"
import { changeable, matching, useManageNodes, type ManageStep, type NodeRow, type Plan } from "@/headless/use-hub-assignments"
import type { HubResource, NodeOutcome } from "@/hub-accounts/api"
import { nodeRefused, OUTCOME_LABELS, outcomeReason } from "@/hub-accounts/text"
import { OFFLINE, ONLINE } from "@/store"

export const MANAGE_NODES_TITLE = "Manage nodes"
export const manageDetail = (name: string) => `Choose which nodes may use ${name}. A node that is offline gets the change when it reconnects.`
export const SEARCH_NODES = "Search nodes"
export const SELECT_ALL = "Select all"
export const SELECT_MATCHING = "Select all matching"
export const NO_NODES = "No node is paired with this server yet."
export const NO_MATCH = "No node matches."
export const LOADING_NODES = "Loading nodes…"
export const NOT_MANAGED = "This server does not manage this node."
export const NOT_LENDABLE = "This server cannot lend it."
export const ASSIGNED = "Assigned."
export const ASSIGNED_KEYLESS = "Assigned without its key."
export const LEND_KEY_ON_MODELS = "Lend the key from the node's Models tab"
export const ASSIGNED_KEYED = "Assigned with a key this server no longer stores."
export const ASSIGNED_UNSIGNED = "Assigned without the sign-in this server added since. Take it off and give it again to lend the sign-in."
export const ASSIGNED_SIGNED = "Assigned with a sign-in this server no longer uses."
export const WHEN_ONLINE = "Offline now. It gets it when it reconnects."
export const REVIEW = "Review"
export const BACK = "Back"
export const SAVE = "Save"
export const SAVING = "Saving…"
export const DONE = "Done"
export const CANCEL = "Cancel"
export const RETRY_FAILED = "Retry refused"
export const REFUSED_ONLY = "Refused only"
export const NOTHING_TO_SAVE = "Nothing left to change."
export const STEP_LABELS: Record<ManageStep, string> = { targets: "Nodes", review: "Review", results: "Results" }
export const addsTo = (count: number) => `Give it to ${nodes(count)}`
export const removesFrom = (count: number) => `Take it off ${nodes(count)}`
export const MOVED = "The server's assignments changed while you were choosing, so it saved nothing. The plan below compares your choices with what the nodes hold now. Save again to apply it."
export const movedNodes = (labels: readonly string[]) => `Changed since you opened this: ${labels.join(", ")}.`
const STEPS: ManageStep[] = ["targets", "review", "results"]
const SHEET = "sm:max-w-lg max-sm:h-[calc(100dvh-2rem)]"

function nodes(count: number) {
  return count === 1 ? "1 node" : `${count} nodes`
}

/** How many results came out each way, such as "2 assigned, 1 refused". */
export function resultSummary(results: readonly NodeOutcome[]): string {
  const counts = new Map<string, number>()
  for (const result of results) counts.set(OUTCOME_LABELS[result.outcome], (counts.get(OUTCOME_LABELS[result.outcome]) ?? 0) + 1)
  return [...counts].map(([label, count]) => `${count} ${label.toLowerCase()}`).join(", ")
}

/** Whether `result` left the node holding a model without the key the change asked to lend with it. */
const keptKeyless = (result: NodeOutcome) =>
  (result.outcome === "assigned" || result.outcome === "already_assigned") && result.keyless === true && result.resource.keyless !== true

/** What a node holds of `resource`, said apart from what this server offers now when the two differ by the key. */
function heldDetail(row: NodeRow, resource: HubResource): string {
  if (resource.kind === "mcp") return row.keyless === (resource.keyless === true) ? ASSIGNED : row.keyless ? ASSIGNED_UNSIGNED : ASSIGNED_SIGNED
  if (row.keyless === (resource.keyless === true)) return row.keyless ? ASSIGNED_KEYLESS : ASSIGNED
  return row.keyless ? `${ASSIGNED_KEYLESS} ${LEND_KEY_ON_MODELS}.` : ASSIGNED_KEYED
}

/** How many nodes would hold `resource` with its credential once `plan` saves: those that keep one they hold with it,
 * and those it gives it to, unless it lends it keyless. A keyless assignment shares no identity. */
export function signsInAsHub(rows: readonly NodeRow[], plan: Plan, resource: HubResource): number {
  const removed = new Set(plan.remove.map((row) => row.id))
  const kept = rows.filter((row) => row.holds && !row.keyless && !removed.has(row.id)).length
  return kept + (resource.keyless === true ? 0 : plan.add.length)
}

/** Why a row reads as it does, or how a change reaches it. */
function rowDetail(row: NodeRow, resource: HubResource, lendable: boolean, chosen: boolean): string | null {
  if (!row.managed && !row.holds) return NOT_MANAGED
  if (row.refused !== undefined) return nodeRefused(resource, row.refused)
  if (row.holds) return heldDetail(row, resource)
  if (!lendable) return NOT_LENDABLE
  return chosen && !row.online ? WHEN_ONLINE : null
}

/** What the Manage nodes dialog changes, and what it says of it. */
export interface ManagedResource {
  resource: HubResource
  name: string
  lendable: boolean
  sharingWarning?: string
  onChanged: () => void
}

/** Which nodes may use one of the hub's accounts or models, changed for many nodes at once: choose the nodes, check
 * the plan, then read what the hub did for each. `onChanged` hears each save. */
export function ManageNodesDialog({ resource, name, lendable, sharingWarning, onChanged, open, onOpenChange, opener }: ManagedResource & { open: boolean; onOpenChange: (open: boolean) => void; opener: RefObject<HTMLButtonElement | null> }) {
  const flow = useManageNodes(resource, open, onChanged)
  const heading = useRef<HTMLHeadingElement>(null)
  useEffect(() => {
    if (open && flow.step !== "targets") heading.current?.focus()
  }, [open, flow.step])
  const sharersAfter = signsInAsHub(flow.rows, flow.plan, resource)
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className={SHEET} onCloseAutoFocus={(event) => { event.preventDefault(); opener.current?.focus() }} data-testid="manage-nodes-dialog">
        <DialogHeader>
          <DialogHelpTitle topic="hub-assignments">{MANAGE_NODES_TITLE}</DialogHelpTitle>
          <DialogDescription>{manageDetail(name)}</DialogDescription>
          <ol className="flex gap-3 text-xs text-muted-foreground" aria-label={MANAGE_NODES_TITLE}>
            {STEPS.map((step) => (
              <li key={step} aria-current={flow.step === step ? "step" : undefined} className="aria-[current=step]:font-medium aria-[current=step]:text-foreground">{STEP_LABELS[step]}</li>
            ))}
          </ol>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-3">
          {flow.step !== "targets" && <h3 ref={heading} tabIndex={-1} className="sr-only">{STEP_LABELS[flow.step]}</h3>}
          {flow.failure && <Notice tone="danger" role="alert" data-testid="manage-nodes-failed">{flow.failure}</Notice>}
          {flow.reply === null && !flow.failure && <p role="status" className="text-muted-foreground">{LOADING_NODES}</p>}
          {flow.reply !== null && flow.step === "targets" && <Targets flow={flow} resource={resource} lendable={lendable} />}
          {flow.step === "review" && <Review plan={flow.plan} moved={flow.moved} warning={sharingWarning !== undefined && sharersAfter > 1 ? sharingWarning : undefined} />}
          {flow.step === "results" && <Results results={flow.results} label={flow.label} />}
          {flow.saveFailure && <Notice tone="danger" role="alert" data-testid="manage-nodes-save-failed">{flow.saveFailure}</Notice>}
          <p role="status" className="sr-only">{flow.saving ? SAVING : ""}</p>
        </DialogBody>
        <DialogFooter>
          {flow.step === "targets" && (
            <>
              <DialogClose asChild><Button variant="outline" className="pointer-coarse:min-h-11">{CANCEL}</Button></DialogClose>
              <Button disabled={flow.plan.add.length + flow.plan.remove.length === 0} onClick={() => flow.setStep("review")} className="pointer-coarse:min-h-11" data-testid="manage-nodes-review">
                {REVIEW}
              </Button>
            </>
          )}
          {flow.step === "review" && (
            <>
              <Button variant="outline" disabled={flow.saving} onClick={() => flow.setStep("targets")} className="pointer-coarse:min-h-11">{BACK}</Button>
              <Button disabled={flow.saving || flow.plan.add.length + flow.plan.remove.length === 0} onClick={() => void flow.save()} className="pointer-coarse:min-h-11" data-testid="manage-nodes-save">
                {flow.saving ? SAVING : SAVE}
              </Button>
            </>
          )}
          {flow.step === "results" && (
            <>
              {flow.failed.length > 0 && <Button variant="outline" disabled={flow.saving} onClick={() => void flow.retryFailed()} className="pointer-coarse:min-h-11" data-testid="manage-nodes-retry">{RETRY_FAILED}</Button>}
              <DialogClose asChild><Button className="pointer-coarse:min-h-11" data-testid="manage-nodes-done">{DONE}</Button></DialogClose>
            </>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

type Flow = ReturnType<typeof useManageNodes>

/** The searchable list of paired nodes, each a box that gives or takes the resource. */
function Targets({ flow, resource, lendable }: { flow: Flow; resource: HubResource; lendable: boolean }) {
  const id = useId()
  const shown = matching(flow.rows, flow.query)
  const open = shown.filter((row) => changeable(row, lendable))
  const chosen = open.filter(flow.chosen).length
  const all = chosen === open.length ? true : chosen === 0 ? false : "indeterminate"
  if (flow.rows.length === 0) return <p className="text-muted-foreground">{NO_NODES}</p>
  return (
    <StickyStack
      className="-mx-4 flex flex-col gap-2 px-4 pb-2"
      header={
        <>
          <div className="relative">
            <SearchIcon aria-hidden className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
            <Input type="search" aria-label={SEARCH_NODES} placeholder={SEARCH_NODES} value={flow.query} onChange={(event) => flow.setQuery(event.target.value)} className="pl-8 pointer-coarse:min-h-11" data-testid="manage-nodes-search" />
          </div>
          {open.length > 0 && (
            <div className="flex items-center gap-3">
              <Checkbox id={`${id}-all`} checked={open.length > 0 && all} onCheckedChange={() => flow.chooseMatching(lendable)} data-testid="manage-nodes-all" />
              <Label htmlFor={`${id}-all`}>{flow.query.trim() === "" ? SELECT_ALL : SELECT_MATCHING}</Label>
            </div>
          )}
        </>
      }
    >
      {shown.length === 0 && <p className="text-muted-foreground">{NO_MATCH}</p>}
      <ul className="flex flex-col divide-y">
        {shown.map((row) => {
          const chosen = flow.chosen(row)
          const detail = rowDetail(row, resource, lendable, chosen)
          return (
            <li key={row.id} className="flex items-start gap-3 py-2.5" data-testid="manage-nodes-row" data-node={row.id}>
              <Checkbox id={`${id}-${row.id}`} checked={chosen} disabled={!changeable(row, lendable)} onCheckedChange={(checked) => flow.choose(row, checked === true)} aria-describedby={detail ? `${id}-${row.id}-detail` : undefined} className="mt-0.5 pointer-coarse:mt-0" />
              <div className="flex min-w-0 flex-1 flex-col gap-1">
                <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
                  <Label htmlFor={`${id}-${row.id}`} className="font-medium break-words">{row.label}</Label>
                  <StatusPill size="sm" tone={row.online ? "ok" : "muted"} label={row.online ? ONLINE : OFFLINE} />
                </div>
                {detail && <p id={`${id}-${row.id}-detail`} className="text-xs text-muted-foreground">{detail}</p>}
              </div>
            </li>
          )
        })}
      </ul>
    </StickyStack>
  )
}

function PlannedNodes({ title, rows, testId }: { title: string; rows: readonly NodeRow[]; testId: string }) {
  if (rows.length === 0) return null
  return (
    <section aria-label={title} className="flex flex-col gap-1" data-testid={testId}>
      <h4 className="font-medium">{title}</h4>
      <ul className="flex flex-col gap-1">
        {rows.map((row) => (
          <li key={row.id} className="flex flex-col">
            <span>{row.label}</span>
            {testId === "manage-nodes-adds" && !row.online && <span className="text-xs text-muted-foreground">{WHEN_ONLINE}</span>}
          </li>
        ))}
      </ul>
    </section>
  )
}

/** What saving will change, and what changed under it since the list was read. */
function Review({ plan, moved, warning }: { plan: Plan; moved: string[] | null; warning?: string }) {
  return (
    <>
      {moved !== null && (
        <Notice tone="warning" role="alert" data-testid="manage-nodes-moved">
          {MOVED}
          {moved.length > 0 && ` ${movedNodes(moved)}`}
        </Notice>
      )}
      <PlannedNodes title={addsTo(plan.add.length)} rows={plan.add} testId="manage-nodes-adds" />
      <PlannedNodes title={removesFrom(plan.remove.length)} rows={plan.remove} testId="manage-nodes-removes" />
      {plan.add.length + plan.remove.length === 0 && <p className="text-muted-foreground">{NOTHING_TO_SAVE}</p>}
      {warning && <Notice tone="warning" data-testid="manage-nodes-warning"><span className="whitespace-pre-wrap">{warning}</span></Notice>}
    </>
  )
}

/** What the hub did for each node, the refused ones alone on request while any were refused. */
function Results({ results, label }: { results: readonly NodeOutcome[]; label: (node: string) => string }) {
  const [refusedOnly, setRefusedOnly] = useState(false)
  const refused = results.filter((result) => result.outcome === "refused")
  const shown = refusedOnly && refused.length > 0 ? refused : results
  return (
    <StickyStack
      className="-mx-4 flex flex-col gap-2 px-4 pb-2"
      header={
        <>
          <p role="status" data-testid="manage-nodes-summary">{resultSummary(results)}</p>
          {refused.length > 0 && (
            <Button size="sm" variant="outline" aria-pressed={refusedOnly} onClick={() => setRefusedOnly(!refusedOnly)} className="self-start pointer-coarse:min-h-11" data-testid="manage-nodes-refused-only">
              {REFUSED_ONLY} ({refused.length})
            </Button>
          )}
        </>
      }
    >
      <ul className="flex flex-col divide-y">
        {shown.map((result) => {
          const reason = outcomeReason(result)
          return (
            <li key={result.node} className="flex flex-col gap-1 py-2.5" data-testid="manage-nodes-result" data-node={result.node} data-outcome={result.outcome}>
              <div className="flex flex-wrap items-center gap-2">
                <span className="font-medium break-words">{label(result.node)}</span>
                <StatusPill size="sm" tone={result.outcome === "refused" ? "error" : "ok"} label={OUTCOME_LABELS[result.outcome]} />
              </div>
              {reason && <p className="text-xs text-muted-foreground">{reason}</p>}
              {keptKeyless(result) && result.resource.kind === "mcp" && <p className="text-xs text-muted-foreground" data-testid="manage-nodes-kept-keyless">{ASSIGNED_UNSIGNED}</p>}
              {keptKeyless(result) && result.resource.kind !== "mcp" && (
                <p className="text-xs text-muted-foreground" data-testid="manage-nodes-kept-keyless">
                  {`${ASSIGNED_KEYLESS} `}
                  <Link to="/nodes/$node/models" params={{ node: result.node }} className="text-primary underline-offset-2 hover:underline">{LEND_KEY_ON_MODELS}</Link>
                  .
                </p>
              )}
            </li>
          )
        })}
      </ul>
    </StickyStack>
  )
}
