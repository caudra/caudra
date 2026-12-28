import { useEffect, useId, useRef, useState, type RefObject } from "react"
import { Link } from "@tanstack/react-router"
import { SearchIcon } from "lucide-react"

import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Sticky, StickyStack } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Dialog, DialogBody, DialogClose, DialogContent, DialogDescription, DialogFooter, DialogHeader } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Label } from "#web/components/ui/label"
import { DialogHelpTitle } from "#web/docs/help-button"
import { MachineMark } from "#web/nodes/machine-mark"
import { changeable, matching, switchesOf, useManageNodes, type HubOutcome, type HubSide, type ManageStep, type NodeRow, type Plan, type Sibling } from "@/headless/use-hub-assignments"
import { useLentOffer, type LentUse } from "@/headless/use-lent-offer"
import type { HubResource, NodeOutcome } from "@/hub-provider-accounts/api"
import { LENT_IN_USE, LENT_NOT_LISTED, lentOfferLabel, nodeRefused, OPEN_MODELS_TAB, OUTCOME_LABELS, outcomeReason, PUTTING_IN_USE, switchOutcome } from "@/hub-provider-accounts/text"
import { sameNameWarning } from "@/library/text"
import { SELF_NODE } from "@/lib/node"
import { OFFLINE, ONLINE } from "@/store"

export const MANAGE_NODES_TITLE = "Manage nodes"
export const manageDetail = (name: string, hub: boolean) =>
  `${hub ? `Choose whether this hub uses ${name} and which nodes may use it.` : `Choose which nodes may use ${name}.`} A node that is offline gets the change when it reconnects.`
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
export const switches = (count: number) => `Switch ${nodes(count)}`
export const usesSibling = (sibling: string) => `Uses ${sibling}`
export const switchFrom = (sibling: string, name: string) => `Switch from ${sibling} to ${name}`
export const MOVED = "Something changed while you were choosing, so the changes below were not saved. The plan compares your choices with what holds now. Save again to apply it."
export const THIS_HUB = "This hub"
export const movedNodes = (labels: readonly string[]) => `Changed since you opened this: ${labels.join(", ")}.`
const STEPS: ManageStep[] = ["targets", "review", "results"]
const SHEET = "sm:max-w-lg max-sm:h-[calc(100dvh-2rem)]"
export const INLINE_MARK = "mr-1.5 inline-block align-[-0.125em]"

function nodes(count: number) {
  return count === 1 ? "1 node" : `${count} nodes`
}

/** How many results came out each way, such as "2 assigned, 1 refused". */
export function resultSummary(results: readonly NodeOutcome[]): string {
  const counts = new Map<string, number>()
  for (const result of results) counts.set(OUTCOME_LABELS[result.outcome], (counts.get(OUTCOME_LABELS[result.outcome]) ?? 0) + 1)
  return [...counts].map(([label, count]) => `${count} ${label.toLowerCase()}`).join(", ")
}

/** Whether `resource` is lent without its key. An env entry has none to keep back. */
const lentKeyless = (resource: HubResource) => "keyless" in resource && resource.keyless === true

/** Whether `result` left the node holding a model without the key the change asked to lend with it. */
const keptKeyless = (result: NodeOutcome) =>
  (result.outcome === "assigned" || result.outcome === "already_assigned") && result.keyless === true && !lentKeyless(result.resource)

/** What a node holds of `resource`, said apart from what this server offers now when the two differ by the key. */
function heldDetail(row: NodeRow, resource: HubResource): string {
  if (resource.kind !== "provider_account" && resource.kind !== "endpoint" && resource.kind !== "mcp") return ASSIGNED
  if (resource.kind === "mcp") return row.keyless === (resource.keyless === true) ? ASSIGNED : row.keyless ? ASSIGNED_UNSIGNED : ASSIGNED_SIGNED
  if (row.keyless === (resource.keyless === true)) return row.keyless ? ASSIGNED_KEYLESS : ASSIGNED
  return row.keyless ? `${ASSIGNED_KEYLESS} ${LEND_KEY_ON_MODELS}.` : ASSIGNED_KEYED
}

/** How many nodes would hold `resource` with its account once `plan` saves: those that keep one they hold with it,
 * and those it gives it to, unless it lends it keyless. A keyless assignment shares no identity. */
export function signsInAsHub(rows: readonly NodeRow[], plan: Plan, resource: HubResource): number {
  const removed = new Set(plan.remove.map((row) => row.id))
  const kept = rows.filter((row) => row.holds && !row.keyless && !removed.has(row.id)).length
  return kept + (lentKeyless(resource) ? 0 : plan.add.length)
}

/** Why a row reads as it does, or how a change reaches it. */
function rowDetail(row: NodeRow, resource: HubResource, name: string, lendable: boolean, unlendable: string | undefined, chosen: boolean): string | null {
  if (!row.managed && !row.holds) return NOT_MANAGED
  if (row.refused !== undefined) return nodeRefused(resource, row.refused)
  if (row.holds) return heldDetail(row, resource)
  if (!lendable) return unlendable ?? NOT_LENDABLE
  if (row.held !== undefined) return chosen ? switchFrom(heldLabels(row), name) : usesSibling(heldLabels(row))
  return chosen && !row.online ? WHEN_ONLINE : null
}

const heldLabels = (row: NodeRow) => row.held?.map((sibling) => sibling.label).join(", ") ?? ""

/** What this hub's own row says of a change to it, in review and in the results. */
export interface HubWords {
  review: { on: string; off: string }
  result: { on: string; off: string }
  /** What turning it on replaces, said on the row while it is chosen. */
  replaces?: string
}

/** This hub's own row of the dialog, which sets whether its own sessions use the resource. */
export type HubRow = HubSide & HubWords

/** What the Manage nodes dialog changes, and what it says of it. `unlendable` says why no node may gain it. */
export interface ManagedResource {
  resource: HubResource
  name: string
  lendable: boolean
  unlendable?: string
  sharingWarning?: string
  hub?: HubRow
  /** The resources a node holds at most one of alongside this one, which giving it this one switches from. */
  siblings?: Sibling[]
  /** Why every node this hub manages holds it whatever is chosen here, said on each of their rows: a library entry
   * that goes to all of them. */
  allNodes?: string
  onChanged: () => void
}

/** Which nodes may use one of the hub's accounts or models, changed for many nodes at once: choose the nodes, check
 * the plan, then read what the hub did for each. `onChanged` hears each save. */
export function ManageNodesDialog({ resource, name, lendable, unlendable, sharingWarning, hub, siblings, allNodes, onChanged, open, onOpenChange, opener }: ManagedResource & { open: boolean; onOpenChange: (open: boolean) => void; opener: RefObject<HTMLButtonElement | null> }) {
  const flow = useManageNodes(resource, open, onChanged, hub, siblings)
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
          <DialogDescription>{manageDetail(name, hub !== undefined)}</DialogDescription>
          <ol className="flex gap-3 text-xs text-muted-foreground" aria-label={MANAGE_NODES_TITLE}>
            {STEPS.map((step) => (
              <li key={step} aria-current={flow.step === step ? "step" : undefined} className="aria-[current=step]:font-medium aria-[current=step]:text-foreground">{STEP_LABELS[step]}</li>
            ))}
          </ol>
        </DialogHeader>
        <DialogBody className="relative flex flex-col gap-3">
          {flow.step !== "targets" && <h3 ref={heading} tabIndex={-1} className="sr-only">{STEP_LABELS[flow.step]}</h3>}
          {flow.failure && <Notice tone="danger" role="alert" data-testid="manage-nodes-failed">{flow.failure}</Notice>}
          {flow.reply === null && !flow.failure && <p role="status" className="text-muted-foreground">{LOADING_NODES}</p>}
          {flow.reply !== null && flow.step === "targets" && <Targets flow={flow} resource={resource} name={name} lendable={lendable} unlendable={unlendable} hub={hub} allNodes={allNodes} />}
          {flow.step === "review" && <Review flow={flow} hub={hub} name={name} warning={sharingWarning !== undefined && sharersAfter > 1 ? sharingWarning : undefined} />}
          {flow.step === "results" && <Results results={flow.results} switched={flow.switched} siblings={siblings ?? []} hubResult={flow.hubResult} hub={hub} label={flow.label} />}
          {flow.step === "results" && resource.kind === "endpoint" && <LentOffer resource={resource} name={name} results={flow.results} online={flow.online} label={flow.label} />}
          {flow.step === "results" && flow.sameNames.length > 0 && (
            <Notice tone="warning" data-testid="manage-nodes-same-name">
              {flow.sameNames.flatMap((same) => same.nodes.map((node) => <p key={`${same.id}-${node}`}>{sameNameWarning(node === SELF_NODE ? THIS_HUB : flow.label(node), same.name)}</p>))}
            </Notice>
          )}
          {flow.saveFailure && <Notice tone="danger" role="alert" data-testid="manage-nodes-save-failed">{flow.saveFailure}</Notice>}
          <p role="status" className="sr-only">{flow.saving ? SAVING : ""}</p>
        </DialogBody>
        <DialogFooter>
          {flow.step === "targets" && (
            <>
              <DialogClose asChild><Button variant="outline" className="pointer-coarse:min-h-11">{CANCEL}</Button></DialogClose>
              <Button disabled={flow.changes === 0} onClick={() => flow.setStep("review")} className="pointer-coarse:min-h-11" data-testid="manage-nodes-review">
                {REVIEW}
              </Button>
            </>
          )}
          {flow.step === "review" && (
            <>
              <Button variant="outline" disabled={flow.saving} onClick={() => flow.setStep("targets")} className="pointer-coarse:min-h-11">{BACK}</Button>
              <Button disabled={flow.saving || flow.changes === 0} onClick={() => void flow.save()} className="pointer-coarse:min-h-11" data-testid="manage-nodes-save">
                {flow.saving ? SAVING : SAVE}
              </Button>
            </>
          )}
          {flow.step === "results" && (
            <>
              {(flow.failed.length > 0 || flow.hubFailed) && <Button variant="outline" disabled={flow.saving} onClick={() => void flow.retryFailed()} className="pointer-coarse:min-h-11" data-testid="manage-nodes-retry">{RETRY_FAILED}</Button>}
              <DialogClose asChild><Button className="pointer-coarse:min-h-11" data-testid="manage-nodes-done">{DONE}</Button></DialogClose>
            </>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

type Flow = ReturnType<typeof useManageNodes>

/** This hub's own row, apart from the nodes and their search: whether its own sessions use the resource. */
function HubTarget({ flow, hub, id }: { flow: Flow; hub: HubRow; id: string }) {
  return (
    <div className="flex items-start gap-3 border-b pb-2.5" data-testid="manage-nodes-hub">
      <Checkbox id={`${id}-hub`} checked={flow.hubChosen} disabled={!hub.changeable} onCheckedChange={(checked) => flow.chooseHub(checked === true)} aria-describedby={hub.fixed ? `${id}-hub-detail` : undefined} className="mt-0.5 pointer-coarse:mt-0" />
      <div className="flex min-w-0 flex-1 flex-col gap-1">
        <Label htmlFor={`${id}-hub`} className="font-medium"><MachineMark node={SELF_NODE} />{THIS_HUB}</Label>
        {hub.fixed && <p id={`${id}-hub-detail`} className="text-xs text-muted-foreground">{hub.fixed}</p>}
        {hub.replaces && flow.hubChosen && !hub.on && <p className="text-xs text-muted-foreground" data-testid="manage-nodes-hub-replaces">{hub.replaces}</p>}
      </div>
    </div>
  )
}

/** This hub's row, when it has one, then the searchable list of paired nodes, each a box that gives or takes the
 * resource. Select all reaches this hub's row too. While no node may gain the resource, only the nodes that still
 * hold it are listed, so each can lose it. */
function Targets({ flow, resource, name, lendable, unlendable, hub, allNodes }: { flow: Flow; resource: HubResource; name: string; lendable: boolean; unlendable?: string; hub?: HubRow; allNodes?: string }) {
  const id = useId()
  const listed = lendable ? flow.rows : flow.rows.filter((row) => row.holds)
  const shown = matching(listed, flow.query)
  const toAll = allNodes !== undefined
  const fixed = (row: NodeRow) => toAll && row.managed
  const open = shown.filter((row) => changeable(row, lendable, toAll))
  const withHub = hub?.changeable === true
  const choices = open.length + (withHub ? 1 : 0)
  const chosen = open.filter(flow.chosen).length + (withHub && flow.hubChosen ? 1 : 0)
  const all = chosen === choices ? true : chosen === 0 ? false : "indeterminate"
  const hubRow = hub && <HubTarget flow={flow} hub={hub} id={id} />
  if (listed.length === 0) {
    return (
      <>
        {hubRow}
        <p className="text-muted-foreground" data-testid="manage-nodes-none">{flow.rows.length === 0 ? NO_NODES : (unlendable ?? NOT_LENDABLE)}</p>
      </>
    )
  }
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
              <Checkbox id={`${id}-all`} checked={all} onCheckedChange={() => flow.chooseMatching(lendable, toAll)} data-testid="manage-nodes-all" />
              <Label htmlFor={`${id}-all`}>{flow.query.trim() === "" ? SELECT_ALL : SELECT_MATCHING}</Label>
            </div>
          )}
        </>
      }
    >
      {hubRow}
      {shown.length === 0 && <p className="text-muted-foreground">{NO_MATCH}</p>}
      <ul className="flex flex-col divide-y">
        {shown.map((row) => {
          const chosen = fixed(row) || flow.chosen(row)
          const detail = allNodes !== undefined && row.managed ? allNodes : rowDetail(row, resource, name, lendable, unlendable, chosen)
          return (
            <li key={row.id} className="flex items-start gap-3 py-2.5" data-testid="manage-nodes-row" data-node={row.id}>
              <Checkbox id={`${id}-${row.id}`} checked={chosen} disabled={!changeable(row, lendable, toAll)} onCheckedChange={(checked) => flow.choose(row, checked === true)} aria-describedby={detail ? `${id}-${row.id}-detail` : undefined} className="mt-0.5 pointer-coarse:mt-0" />
              <div className="flex min-w-0 flex-1 flex-col gap-1">
                <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
                  <Label htmlFor={`${id}-${row.id}`} className="font-medium break-words"><MachineMark node={row.id} />{row.label}</Label>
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

function PlannedNodes({ title, rows, testId, detail }: { title: string; rows: readonly NodeRow[]; testId: string; detail?: (row: NodeRow) => string }) {
  if (rows.length === 0) return null
  return (
    <section aria-label={title} className="flex flex-col gap-1" data-testid={testId}>
      <Sticky className="-mx-4 -mt-0.5 -mb-1.25 px-4 pt-0.5 pb-1"><h4 className="font-medium">{title}</h4></Sticky>
      <ul className="flex flex-col gap-1">
        {rows.map((row) => (
          <li key={row.id} className="flex flex-col">
            <span><MachineMark node={row.id} className={INLINE_MARK} />{row.label}</span>
            {detail && <span className="text-xs text-muted-foreground">{detail(row)}</span>}
            {testId !== "manage-nodes-removes" && !row.online && <span className="text-xs text-muted-foreground">{WHEN_ONLINE}</span>}
          </li>
        ))}
      </ul>
    </section>
  )
}

/** What saving will change, what changed under it since the list was read, and what an earlier save already did for
 * this hub. */
function Review({ flow, hub, name, warning }: { flow: Flow; hub?: HubRow; name: string; warning?: string }) {
  const { plan, moved, hubChange } = flow
  const switched = switchesOf(plan)
  const added = plan.add.filter((row) => row.held === undefined)
  const changed = moved === null ? [] : [...(flow.hubMoved ? [THIS_HUB] : []), ...moved]
  return (
    <>
      {moved !== null && (
        <Notice tone="warning" role="alert" data-testid="manage-nodes-moved">
          {MOVED}
          {changed.length > 0 && ` ${movedNodes(changed)}`}
        </Notice>
      )}
      {hub && flow.hubResult && <HubOutcomeRow outcome={flow.hubResult} hub={hub} testId="manage-nodes-hub-saved" />}
      {hub && hubChange !== null && <h4 className="font-medium" data-testid="manage-nodes-hub-change">{hubChange ? hub.review.on : hub.review.off}</h4>}
      <PlannedNodes title={addsTo(added.length)} rows={added} testId="manage-nodes-adds" />
      <PlannedNodes title={switches(switched.length)} rows={switched} testId="manage-nodes-switches" detail={(row) => switchFrom(heldLabels(row), name)} />
      <PlannedNodes title={removesFrom(plan.remove.length)} rows={plan.remove} testId="manage-nodes-removes" />
      {flow.changes === 0 && <p className="text-muted-foreground">{NOTHING_TO_SAVE}</p>}
      {warning && <Notice tone="warning" data-testid="manage-nodes-warning"><span className="whitespace-pre-wrap">{warning}</span></Notice>}
    </>
  )
}

/** What a save did for this hub, as its result row's pill says it. */
const hubOutcomeLabel = (outcome: HubOutcome, hub: HubWords) => (outcome.refused !== undefined ? OUTCOME_LABELS.refused : outcome.on ? hub.result.on : hub.result.off)

/** This hub's row of what a save did, in the results and in review once a node write failed after it. */
function HubOutcomeRow({ outcome, hub, testId }: { outcome: HubOutcome; hub: HubWords; testId: string }) {
  const refused = outcome.refused !== undefined
  return (
    <div className="flex flex-col gap-1 py-2.5" data-testid={testId} data-outcome={refused ? "refused" : outcome.on ? "on" : "off"}>
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-medium"><MachineMark node={SELF_NODE} className={INLINE_MARK} />{THIS_HUB}</span>
        <StatusPill size="sm" tone={refused ? "error" : "ok"} label={hubOutcomeLabel(outcome, hub)} />
      </div>
      {outcome.refused && <p className="text-xs text-muted-foreground">{outcome.refused}</p>}
    </div>
  )
}

const LENT_USE_TEXT: Record<Exclude<LentUse["state"], "refused">, string> = { used: LENT_IN_USE, unlisted: LENT_NOT_LISTED }

/** Offers to put a model just lent in use on the nodes it went to whose class of models is off, then says what
 * that did on each, with a way to each node's Models tab where it did not. */
function LentOffer({ resource, name, results, online, label }: { resource: HubResource; name: string; results: readonly NodeOutcome[]; online: (node: string) => boolean; label: (node: string) => string }) {
  const offer = useLentOffer(resource, results, online)
  if (offer.kind === null) return null
  if (offer.outcomes === null) {
    if (offer.offNodes.length === 0) return null
    return (
      <Button variant="outline" disabled={offer.using} onClick={() => void offer.putInUse()} className="self-start pointer-coarse:min-h-11" data-testid="manage-nodes-use-lent">
        {offer.using ? PUTTING_IN_USE : lentOfferLabel(name, offer.offNodes.length, offer.kind)}
      </Button>
    )
  }
  return (
    <ul className="flex flex-col gap-1" data-testid="manage-nodes-lent-uses">
      {offer.outcomes.map((outcome) => (
        <li key={outcome.node} className="flex flex-col" data-testid="manage-nodes-lent-use" data-node={outcome.node} data-state={outcome.state}>
          <span className="font-medium break-words"><MachineMark node={outcome.node} className={INLINE_MARK} />{label(outcome.node)}</span>
          <span className="text-xs text-muted-foreground">
            {outcome.state === "refused" ? outcome.message : LENT_USE_TEXT[outcome.state]}
            {outcome.state !== "used" && (
              <>
                {" "}
                <Link to="/nodes/$node/models" params={{ node: outcome.node }} className="text-primary underline-offset-2 hover:underline">{OPEN_MODELS_TAB}</Link>
                .
              </>
            )}
          </span>
        </li>
      ))}
    </ul>
  )
}

/** What the hub did for itself and for each node, with what each switch did with the entry the node held before, the
 * refused ones alone on request while any were refused. */
function Results({ results, switched, siblings, hubResult, hub, label }: {
  results: readonly NodeOutcome[]
  switched: readonly NodeOutcome[]
  siblings: readonly Sibling[]
  hubResult: HubOutcome | null
  hub?: HubWords
  label: (node: string) => string
}) {
  const siblingLabel = (resource: HubResource) => (resource.kind === "variable" ? siblings.find((other) => other.id === resource.id)?.label ?? resource.id : "")
  const switchNotes = (node: string) =>
    switched.filter((removal) => removal.node === node).flatMap((removal) => switchOutcome(siblingLabel(removal.resource), removal) ?? [])
  const [refusedOnly, setRefusedOnly] = useState(false)
  const nodesRefused = results.filter((result) => result.outcome === "refused")
  const hubRefused = hubResult?.refused !== undefined
  const refusedCount = nodesRefused.length + (hubRefused ? 1 : 0)
  const filtering = refusedOnly && refusedCount > 0
  const shown = filtering ? nodesRefused : results
  const hubLabel = hub && hubResult ? hubOutcomeLabel(hubResult, hub) : null
  const hubShown = hubLabel !== null && (!filtering || hubRefused)
  const summary = [hubLabel && `1 ${hubLabel.toLowerCase()}`, resultSummary(results)].filter(Boolean).join(", ")
  return (
    <StickyStack
      className="-mx-4 flex flex-col gap-2 px-4 pb-2"
      header={
        <>
          <p role="status" data-testid="manage-nodes-summary">{summary}</p>
          {refusedCount > 0 && (
            <Button size="sm" variant="outline" aria-pressed={refusedOnly} onClick={() => setRefusedOnly(!refusedOnly)} className="self-start pointer-coarse:min-h-11" data-testid="manage-nodes-refused-only">
              {REFUSED_ONLY} ({refusedCount})
            </Button>
          )}
        </>
      }
    >
      <ul className="flex flex-col divide-y">
        {hubShown && hub && hubResult && <li><HubOutcomeRow outcome={hubResult} hub={hub} testId="manage-nodes-hub-result" /></li>}
        {shown.map((result) => {
          const reason = outcomeReason(result)
          return (
            <li key={result.node} className="flex flex-col gap-1 py-2.5" data-testid="manage-nodes-result" data-node={result.node} data-outcome={result.outcome}>
              <div className="flex flex-wrap items-center gap-2">
                <span className="font-medium break-words"><MachineMark node={result.node} className={INLINE_MARK} />{label(result.node)}</span>
                <StatusPill size="sm" tone={result.outcome === "refused" ? "error" : result.outcome === "conflict" ? "warn" : "ok"} label={OUTCOME_LABELS[result.outcome]} />
              </div>
              {reason && <p className="text-xs text-muted-foreground">{reason}</p>}
              {switchNotes(result.node).map((note) => <p key={note} className="text-xs text-muted-foreground" data-testid="manage-nodes-switched">{note}</p>)}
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
