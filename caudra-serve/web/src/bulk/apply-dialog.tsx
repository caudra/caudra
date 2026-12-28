import { useEffect, useId, useRef, useState, type ReactNode, type RefObject } from "react"

import { Notice } from "#web/components/surfaces/notice"
import { PagedList } from "#web/components/surfaces/pager"
import { StatusPill, type PillTone } from "#web/components/surfaces/status-pill"
import { Sticky, StickyStack } from "#web/components/surfaces/sticky"
import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Dialog, DialogBody, DialogClose, DialogContent, DialogDescription, DialogFooter, DialogHeader } from "#web/components/ui/dialog"
import { Label } from "#web/components/ui/label"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { DialogHelpTitle } from "#web/docs/help-button"
import { BACK, CANCEL, DONE, INLINE_MARK, REVIEW, SEARCH_NODES } from "#web/hub-provider-accounts/manage-nodes"
import { MachineMark } from "#web/nodes/machine-mark"
import { GroupedChoices, SearchBox, type ChoiceGroup } from "#web/bulk/grouped-choices"
import { writeReceipt } from "#web/bulk/receipt"
import type { ProviderAccounts } from "@/provider-accounts/api"
import {
  planItems,
  plannedResult,
  settingItem,
  settingOperation,
  STRATEGY_FIELD_LABELS,
  STRATEGY_FIELDS,
  strategyFieldText,
  strategyItem,
  strategyValues,
  valueText,
  type BulkOperation,
  type ItemRead,
  type ReadyRead,
  type TargetRow,
} from "@/bulk/apply"
import { OUTCOME_LABELS, OUTCOMES, outcomeSummary, type NodeResult, type Outcome } from "@/bulk/outcomes"
import { chosenCount } from "@/bulk/words"
import { useBulkApply, useBulkSource, type BulkFlow, type BulkStep, type Progress, type SourceView } from "@/headless/use-bulk-apply"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { matchingNodes, selectAll } from "@/nodes/fleet"
import type { Envelope, SettingField, Stored } from "@/settings/api"
import { APPLIES_LABELS, fieldLabel, uncopyableReason } from "@/settings/form"
import { hubName, listedNodes, OFFLINE, ONLINE, useApp } from "@/store"

export const APPLY_SETTING_TITLE = "Apply settings to nodes"
export const APPLY_STRATEGY_TITLE = "Apply an account strategy to nodes"
export const APPLY_DETAIL = "Caudra reads each node you choose, then saves the change there once. It skips offline nodes and queues nothing for them."
export const RUN_DETAIL = "Caudra reads each node first, then saves the change there once. It skips offline nodes and queues nothing for them."
export const settingDetail = (key: string, after: string) => `Sets ${key} to ${after} on each node you choose.`
export const resetDetail = (key: string) => `Removes ${key} from the caudra.toml of each node you choose, so its default applies there.`
export const settingsDetail = (count: number) => `Copies ${count} settings to each node you choose.`
export const strategyDetail = (providers: string) => `Copies how Auto chooses among ${providers} accounts. Pins and account order stay as each node has them.`
export const COPY_FROM = "Copy from"
export const SEARCH_SETTINGS = "Search settings"
export const SEARCH_PROVIDERS = "Search providers"
export const SETTINGS = "Settings"
export const PROVIDERS = "Providers"
export const NOTHING_TO_COPY = "This node has nothing to copy here. Caudra never copies secrets."
export const NO_CHOICE_MATCH = "Nothing matches."
export const LOADING_SOURCE = "Reading the node…"
export const NEXT = "Next"
export const CLEAR = "Clear"
export const REPLACE_DIFFERENT = "Replace different values"
export const APPLY = "Apply"
export const RETRY_FAILED = "Retry failed"
export const REVIEW_CHANGED = "Review changed nodes"
export const ALL = "All"
export const NO_TARGETS = "No other node is paired with this server yet."
export const NO_MATCH = "No node matches."
export const TARGET_PAGES = "Pages of nodes to choose"
export const RESULT_PAGES = "Pages of results"
export const groupPages = (title: string) => `Pages of ${title.toLowerCase()}`
export const BEFORE = "Now"
export const AFTER = "After"
export const IN_FORCE = "In force"
export const WILL_CHANGE = "Changes"
export const OWN_VALUE = "Has a value of its own"
export const KEEPS_OWN = "Keeps its own value"
export const ALREADY_SET = "Already set"
export const NOT_ATTEMPTED = "Not attempted"
export const NOTHING_TO_APPLY = "No node needs this change."
export const applyTo = (count: number) => `Apply to ${nodes(count)}`
export const reading = ({ done, total }: Progress) => `Read ${done} of ${nodes(total)}…`
export const writing = ({ done, total }: Progress) => `Saved ${done} of ${nodes(total)}…`
export const STEP_LABELS: Record<BulkStep, string> = { what: "Value", targets: "Nodes", review: "Review", results: "Results" }
const SHEET = "sm:max-w-lg max-sm:h-[calc(100dvh-2rem)]"
const TALL = "pointer-coarse:min-h-11"
const BLEED = "-mx-4 px-4"
/** What separates a strategy choice's provider from its field. */
const FIELD_MARK = "/"
const OUTCOME_TONES: Record<Outcome, PillTone> = {
  saved: "ok", unchanged: "muted", skipped: "muted", refused: "error", changed: "warn", not_attempted: "muted", offline: "warn", failed: "error", not_sent: "warn", unknown: "warn",
}

function nodes(count: number) {
  return count === 1 ? "1 node" : `${count} nodes`
}

/** A key of `source` to copy, which the dialog turns into its operation, so the settings page loads none of it. */
export interface SettingSeed {
  source: NodeId
  field: SettingField
  envelope: Envelope
  /** What `source` stored before its last change on the page, null when unset, undefined when the page never saw it. */
  previous: Stored | null | undefined
}

export interface BulkApplyProps {
  /** What to copy, or the kind to choose values of first. */
  start: BulkOperation | SettingSeed | BulkOperation["kind"]
  /** The nodes chosen when the dialog opens. */
  preset?: readonly NodeId[]
  open: boolean
  onOpenChange: (open: boolean) => void
  /** What gets the keyboard back once the dialog closes. */
  opener: RefObject<HTMLElement | null>
}

/** Copies node-owned values to many nodes once: choose them, choose the nodes, check what each holds, then read what
 * each node did. */
export function BulkApplyDialog({ start, preset, open, onOpenChange, opener }: BulkApplyProps) {
  const initial = typeof start === "string" ? null : "field" in start ? settingOperation(start.source, start.field, start.envelope, start.previous) : start
  const kind = typeof start === "string" ? start : (initial?.kind ?? "setting")
  const flow = useBulkApply(initial, open, preset, writeReceipt)
  const heading = useRef<HTMLHeadingElement>(null)
  useEffect(() => {
    if (open && flow.step !== "what") heading.current?.focus()
  }, [open, flow.step])
  const steps: BulkStep[] = initial === null ? ["what", "targets", "review", "results"] : ["targets", "review", "results"]
  const title = kind === "setting" ? APPLY_SETTING_TITLE : APPLY_STRATEGY_TITLE
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className={SHEET} onCloseAutoFocus={(event) => { event.preventDefault(); opener.current?.focus() }} data-testid="bulk-apply-dialog">
        <DialogHeader>
          <DialogHelpTitle topic="bulk-apply">{title}</DialogHelpTitle>
          <DialogDescription>{flow.operation === null ? APPLY_DETAIL : operationDetail(flow.operation)}</DialogDescription>
          <ol className="flex gap-3 text-xs text-muted-foreground" aria-label={title}>
            {steps.map((step) => (
              <li key={step} aria-current={flow.step === step ? "step" : undefined} className="aria-[current=step]:font-medium aria-[current=step]:text-foreground">{STEP_LABELS[step]}</li>
            ))}
          </ol>
        </DialogHeader>
        {flow.step === "what" ? (
          <Choose kind={kind} preset={preset ?? []} pick={flow.pick} />
        ) : (
          <>
            <DialogBody className="flex flex-col gap-3">
              <h3 ref={heading} tabIndex={-1} className="sr-only">{STEP_LABELS[flow.step]}</h3>
              {flow.step === "targets" && <Targets flow={flow} />}
              {flow.step === "review" && <Review flow={flow} />}
              {flow.step === "results" && <Results flow={flow} />}
              <p role="status" className="sr-only" data-testid="bulk-apply-progress">
                {flow.progress !== null ? (flow.step === "review" ? reading(flow.progress) : writing(flow.progress)) : flow.step === "results" ? outcomeSummary(flow.results) : ""}
              </p>
            </DialogBody>
            <DialogFooter>
              <Footer flow={flow} />
            </DialogFooter>
          </>
        )}
      </DialogContent>
    </Dialog>
  )
}

function operationDetail(operation: BulkOperation): string {
  if (operation.kind === "strategy") return `${strategyDetail(operation.items.map((item) => item.label).join(", "))} ${RUN_DETAIL}`
  const [only] = operation.items
  if (only === undefined || operation.items.length > 1) return `${settingsDetail(operation.items.length)} ${RUN_DETAIL}`
  const detail = only.edit.op === "set" ? settingDetail(only.key, valueText({ state: "value", value: only.edit.value }, null)) : resetDetail(only.key)
  return `${detail} ${RUN_DETAIL}`
}

function Footer({ flow }: { flow: BulkFlow }) {
  const cancel = <DialogClose asChild><Button variant="outline" className={TALL}>{CANCEL}</Button></DialogClose>
  switch (flow.step) {
    case "what":
      return cancel
    case "targets":
      return (
        <>
          {cancel}
          <Button disabled={flow.targets.length === 0} onClick={() => void flow.review()} className={TALL} data-testid="bulk-apply-review">{REVIEW}</Button>
        </>
      )
    case "review": {
      const writes = writable(flow)
      return (
        <>
          <Button variant="outline" disabled={flow.progress !== null} onClick={() => flow.setStep("targets")} className={TALL}>{BACK}</Button>
          <Button disabled={flow.progress !== null || writes === 0} onClick={() => void flow.apply()} className={TALL} data-testid="bulk-apply-apply">
            {writes === 0 ? APPLY : applyTo(writes)}
          </Button>
        </>
      )
    }
    case "results":
      return (
        <>
          {flow.changed.length > 0 && <Button variant="outline" disabled={flow.running} onClick={flow.reviewChanged} className={TALL} data-testid="bulk-apply-review-changed">{REVIEW_CHANGED}</Button>}
          {flow.retryable.length > 0 && <Button variant="outline" disabled={flow.running} onClick={() => void flow.retryFailed()} className={TALL} data-testid="bulk-apply-retry">{RETRY_FAILED}</Button>}
          <DialogClose asChild><Button disabled={flow.running} className={TALL} data-testid="bulk-apply-done">{DONE}</Button></DialogClose>
        </>
      )
  }
}

/** How many chosen nodes the review leaves a write for. */
function writable(flow: BulkFlow): number {
  return flow.targets.filter((row) => {
    const read = flow.reads.get(row.id)
    return read?.state === "ready" && planItems(read, flow.replace).writes.length > 0
  }).length
}

/** The source's settings by section, each disabled with why when it can't be copied. */
function settingGroups(view: Extract<SourceView, { state: "settings" }>): ChoiceGroup[] {
  return view.schema.sections.map((section) => ({
    id: section.id,
    title: section.title,
    choices: section.tables.flatMap((table) => table.fields).flatMap((field) => {
      const envelope = view.reply.settings[field.key]
      if (envelope === undefined) return []
      const reason = uncopyableReason(field, envelope)
      return [{ id: field.key, title: fieldLabel(field), detail: reason ?? `${field.key} = ${valueText(envelope.stored, field.default_text)}`, disabled: reason !== null }]
    }),
  })).filter((group) => group.choices.length > 0)
}

function strategyGroups(providerAccounts: ProviderAccounts): ChoiceGroup[] {
  return providerAccounts.providers.map((provider) => ({
    id: provider.provider,
    title: provider.name,
    choices: STRATEGY_FIELDS.map((field) => ({
      id: `${provider.provider}${FIELD_MARK}${field}`, title: STRATEGY_FIELD_LABELS[field], detail: strategyFieldText(strategyValues(provider), field), disabled: false,
    })),
  }))
}

/** The operation `selected` makes of what the source holds, in the order the dialog lists it; null for none. */
function chosenOperation(source: NodeId, view: SourceView, selected: ReadonlySet<string>): BulkOperation | null {
  if (view.state === "settings") {
    const items = view.schema.sections.flatMap((section) => section.tables.flatMap((table) => table.fields)).flatMap((field) => {
      const envelope = view.reply.settings[field.key]
      if (!selected.has(field.key) || envelope === undefined || uncopyableReason(field, envelope) !== null) return []
      return settingItem(field, envelope, undefined) ?? []
    })
    return items.length === 0 ? null : { kind: "setting", source, items }
  }
  if (view.state === "providerAccounts") {
    const items = view.providerAccounts.providers.flatMap((provider) => {
      const fields = STRATEGY_FIELDS.filter((field) => selected.has(`${provider.provider}${FIELD_MARK}${field}`))
      return fields.length === 0 ? [] : [strategyItem(provider, fields)]
    })
    return items.length === 0 ? null : { kind: "strategy", source, items }
  }
  return null
}

/** The node to copy from, then any number of its settings, or of the parts of its providers' strategies. */
function Choose({ kind, preset, pick }: { kind: BulkOperation["kind"]; preset: readonly NodeId[]; pick: (operation: BulkOperation) => void }) {
  const hub = useApp(hubName)
  const sources = [{ id: SELF_NODE, label: hub }, ...useApp(listedNodes).filter((node) => node.kind === "remote" && node.revoked_at === null && node.managed === true && node.online)]
  const [source, setSource] = useState<NodeId>(sources.find((node) => !preset.includes(node.id))?.id ?? SELF_NODE)
  const [selected, setSelected] = useState<ReadonlySet<string>>(new Set())
  const [query, setQuery] = useState("")
  const view = useBulkSource(kind, source)
  const id = useId()
  const groups = view.state === "settings" ? settingGroups(view) : view.state === "providerAccounts" ? strategyGroups(view.providerAccounts) : []
  const operation = chosenOperation(source, view, selected)
  const count = selected.size
  return (
    <>
      <DialogBody className="flex flex-col gap-3">
        <div className="flex flex-col gap-1.5">
          <Label htmlFor={`${id}-source`}>{COPY_FROM}</Label>
          <Select value={source} onValueChange={(chosen) => { setSource(chosen as NodeId); setSelected(new Set()) }}>
            <SelectTrigger id={`${id}-source`} className={`w-full ${TALL}`} data-testid="bulk-apply-source">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {sources.map((node) => <SelectItem key={node.id} value={node.id}><MachineMark node={node.id} />{node.label}</SelectItem>)}
            </SelectContent>
          </Select>
        </div>
        {view.state === "loading" && <p role="status" className="text-muted-foreground">{LOADING_SOURCE}</p>}
        {view.state === "failed" && <Notice tone="danger" role="alert">{view.message}</Notice>}
        {(view.state === "settings" || view.state === "providerAccounts") && (groups.length === 0 ? (
          <p className="text-muted-foreground">{NOTHING_TO_COPY}</p>
        ) : (
          <GroupedChoices
            label={kind === "setting" ? SETTINGS : PROVIDERS}
            search={kind === "setting" ? SEARCH_SETTINGS : SEARCH_PROVIDERS}
            query={query}
            onQuery={setQuery}
            groups={groups}
            selected={selected}
            onSelect={setSelected}
            noMatch={NO_CHOICE_MATCH}
          />
        ))}
      </DialogBody>
      <DialogFooter className="items-center max-sm:flex-row max-sm:flex-wrap max-sm:justify-end">
        <div className="mr-auto flex items-center gap-2 max-sm:basis-full">
          <span role="status" className="text-sm text-muted-foreground" data-testid="bulk-apply-selected">{chosenCount(kind, count)}</span>
          {count > 0 && <Button variant="link" size="sm" onClick={() => setSelected(new Set())} className={TALL} data-testid="bulk-apply-clear">{CLEAR}</Button>}
        </div>
        <DialogClose asChild><Button variant="outline" className={TALL}>{CANCEL}</Button></DialogClose>
        <Button className={TALL} disabled={operation === null} onClick={() => operation !== null && pick(operation)} data-testid="bulk-apply-next">{NEXT}</Button>
      </DialogFooter>
    </>
  )
}

function Reach({ online }: { online: boolean }) {
  return <StatusPill size="sm" tone={online ? "ok" : "muted"} label={online ? ONLINE : OFFLINE} />
}

/** Every node the values can go to, searchable, each with a box. */
function Targets({ flow }: { flow: BulkFlow }) {
  const id = useId()
  if (flow.rows.length === 0) return <p className="text-muted-foreground">{NO_TARGETS}</p>
  const shown = matchingNodes(flow.rows, flow.query)
  const chosen = shown.filter((row) => flow.chosen.has(row.id)).length
  const all = chosen === 0 ? false : chosen === shown.length ? true : "indeterminate"
  return (
    <StickyStack
      className={`${BLEED} flex flex-col gap-2 pb-2`}
      header={
        <>
          <SearchBox label={SEARCH_NODES} value={flow.query} onChange={flow.setQuery} testId="bulk-apply-search" />
          {shown.length > 0 && (
            <div className="flex items-center gap-3">
              <Checkbox id={`${id}-all`} checked={all} onCheckedChange={() => flow.chooseAll(shown)} data-testid="bulk-apply-all" />
              <Label htmlFor={`${id}-all`}>{selectAll(shown.length, flow.query.trim() !== "")}</Label>
            </div>
          )}
        </>
      }
    >
      {shown.length === 0 && <p className="text-muted-foreground">{NO_MATCH}</p>}
      <PagedList
        items={shown}
        label={TARGET_PAGES}
        resetKey={flow.query}
        className="flex flex-col divide-y"
        render={(row) => (
          <li key={row.id} className="flex items-start gap-3 py-2.5" data-testid="bulk-apply-row" data-node={row.id}>
            <Checkbox id={`${id}-${row.id}`} checked={flow.chosen.has(row.id)} onCheckedChange={(checked) => flow.choose(row, checked === true)} aria-describedby={row.skip ? `${id}-${row.id}-detail` : undefined} className="mt-0.5 pointer-coarse:mt-0" />
            <div className="flex min-w-0 flex-1 flex-col gap-1">
              <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
                <Label htmlFor={`${id}-${row.id}`} className="font-medium break-words"><MachineMark node={row.id} />{row.label}</Label>
                <Reach online={row.online} />
              </div>
              {row.skip && <p id={`${id}-${row.id}-detail`} className="text-xs text-muted-foreground">{row.skip}</p>}
            </div>
          </li>
        )}
      />
    </StickyStack>
  )
}

type ReadEntry = { row: TargetRow; read: ReadyRead }

/** What each chosen node holds and would hold for each item, each node once, grouped by what the write does to it. */
function Review({ flow }: { flow: BulkFlow }) {
  const id = useId()
  if (flow.progress !== null) return <p className="text-muted-foreground" data-testid="bulk-apply-reading">{reading(flow.progress)}</p>
  const read = flow.targets.flatMap((row) => {
    const answer = flow.reads.get(row.id)
    return answer ? [{ row, read: answer }] : []
  })
  const ready = read.flatMap((entry): ReadEntry[] => (entry.read.state === "ready" ? [{ row: entry.row, read: entry.read }] : []))
  const status = (entry: ReadEntry) => plannedResult(entry.row, entry.read, flow.replace)?.outcome ?? "saved"
  const having = (outcome: Outcome) => ready.filter((entry) => status(entry) === outcome)
  const owning = ready.filter((entry) => entry.read.items.some((item) => item.state === "ready" && item.fit === "different")).length
  const changes = having("saved")
  const unwritten = read.flatMap((entry) => (entry.read.state === "not_attempted" ? [{ row: entry.row, reason: entry.read.reason }] : []))
  const planned = (entry: ReadEntry) => <PlannedRow key={entry.row.id} row={entry.row} read={entry.read} replace={flow.replace} />
  return (
    <>
      {changes.length === 0 && <p className="text-muted-foreground">{NOTHING_TO_APPLY}</p>}
      <Group title={WILL_CHANGE} items={changes} testId="bulk-apply-changes" render={planned} />
      {owning > 0 && (
        <section aria-labelledby={`${id}-own`} className="flex flex-col gap-1" data-testid="bulk-apply-different">
          <GroupTitle id={`${id}-own`} title={OWN_VALUE} count={owning} />
          <div className="flex items-center gap-2">
            <Checkbox id={`${id}-replace`} checked={flow.replace} onCheckedChange={(checked) => flow.setReplace(checked === true)} data-testid="bulk-apply-replace" />
            <Label htmlFor={`${id}-replace`}>{REPLACE_DIFFERENT}</Label>
          </div>
          <PagedList items={having("skipped")} label={groupPages(OWN_VALUE)} render={planned} className="flex flex-col divide-y" />
        </section>
      )}
      <Group title={ALREADY_SET} items={having("unchanged")} testId="bulk-apply-unchanged" render={planned} />
      <Group
        title={NOT_ATTEMPTED}
        items={[...unwritten, ...having("not_attempted")]}
        testId="bulk-apply-not-attempted"
        render={(entry) =>
          "reason" in entry ? (
            <li key={entry.row.id} className="flex flex-col gap-0.5 py-2" data-testid="bulk-apply-planned" data-node={entry.row.id}>
              <span className="font-medium break-words"><MachineMark node={entry.row.id} className={INLINE_MARK} />{entry.row.label}</span>
              <span className="text-xs text-muted-foreground">{entry.reason}</span>
            </li>
          ) : planned(entry)
        }
      />
    </>
  )
}

/** A group's title, which stays in sight while the group scrolls. */
function GroupTitle({ id, title, count }: { id: string; title: string; count: number }) {
  return (
    <Sticky className={`${BLEED} -mt-0.5 -mb-1 pt-0.5 pb-0.75`}>
      <h4 id={id} className="font-medium">{title} ({count})</h4>
    </Sticky>
  )
}

/** A titled group of the review, a page at a time, absent while empty. */
function Group<T>({ title, items, testId, render }: { title: string; items: readonly T[]; testId: string; render: (item: T) => ReactNode }) {
  const id = useId()
  if (items.length === 0) return null
  return (
    <section aria-labelledby={id} className="flex flex-col gap-1" data-testid={testId}>
      <GroupTitle id={id} title={title} count={items.length} />
      <PagedList items={items} label={groupPages(title)} render={render} className="flex flex-col divide-y" />
    </section>
  )
}

/** One node, and for each item what it holds now and after, what is in force where that differs, and when a change
 * applies. With several items, each says when the node leaves it as it is. */
function PlannedRow({ row, read, replace }: { row: TargetRow; read: ReadyRead; replace: boolean }) {
  const [only] = read.items
  const single = read.items.length === 1 ? only : undefined
  return (
    <li className="flex flex-col gap-1.5 py-2" data-testid="bulk-apply-planned" data-node={row.id} data-fit={single?.state === "ready" ? single.fit : undefined}>
      <span className="flex flex-wrap items-center gap-2 font-medium break-words">
        <span><MachineMark node={row.id} className={INLINE_MARK} />{row.label}</span>
        {single?.state === "ready" && <AppliesBadge applies={single.view.applies} />}
      </span>
      {read.items.map((item) => <ItemPlan key={item.key} item={item} named={single === undefined} replace={replace} />)}
    </li>
  )
}

function AppliesBadge({ applies }: { applies: NodeResult["applies"] | null }) {
  if (applies === undefined || applies === null || applies === "now") return null
  return <Badge variant="outline" className="text-muted-foreground" data-testid="bulk-apply-applies">{APPLIES_LABELS[applies]}</Badge>
}

function ItemPlan({ item, named, replace }: { item: ItemRead; named: boolean; replace: boolean }) {
  const note = item.state === "not_attempted" ? item.reason : item.fit === "unchanged" ? ALREADY_SET : item.fit === "different" && !replace ? KEEPS_OWN : null
  return (
    <div className="flex flex-col gap-0.5" data-testid="bulk-apply-item" data-key={item.key}>
      {named && (
        <span className="flex flex-wrap items-center gap-x-2 text-xs">
          <span className="font-medium break-all">{item.label}</span>
          {item.state === "ready" && <AppliesBadge applies={item.view.applies} />}
          {note && <span className="text-muted-foreground">{note}</span>}
        </span>
      )}
      {!named && item.state === "not_attempted" && <span className="text-xs text-muted-foreground">{item.reason}</span>}
      {item.state === "ready" && (
        <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 text-xs">
          <dt className="text-muted-foreground">{BEFORE}</dt>
          <dd className="break-words" data-testid="bulk-apply-before">{item.view.before}</dd>
          {item.fit !== "unchanged" && (
            <>
              <dt className="text-muted-foreground">{AFTER}</dt>
              <dd className="break-words">{item.view.after}</dd>
            </>
          )}
          {item.view.effective && (
            <>
              <dt className="text-muted-foreground">{IN_FORCE}</dt>
              <dd className="break-words">{item.view.effective}</dd>
            </>
          )}
        </dl>
      )}
    </div>
  )
}

/** What each node did, filterable by outcome, with each item's outcome where a node took several. */
function Results({ flow }: { flow: BulkFlow }) {
  const [filter, setFilter] = useState<Outcome | null>(null)
  const present = OUTCOMES.filter((outcome) => flow.results.some((result) => result.outcome === outcome))
  const shown = filter === null ? flow.results : flow.results.filter((result) => result.outcome === filter)
  return (
    <StickyStack
      className={`${BLEED} flex flex-col gap-2 pb-2`}
      header={
        <>
          <p data-testid="bulk-apply-summary">{flow.running && flow.progress ? writing(flow.progress) : outcomeSummary(flow.results)}</p>
          {present.length > 1 && (
            <div role="group" aria-label="Show" className="flex flex-wrap gap-1.5">
              {[null, ...present].map((outcome) => (
                <Button key={outcome ?? "all"} size="sm" variant="outline" aria-pressed={filter === outcome} onClick={() => setFilter(outcome)} className={`aria-pressed:bg-accent ${TALL}`} data-testid="bulk-apply-filter" data-outcome={outcome ?? "all"}>
                  {outcome === null ? ALL : OUTCOME_LABELS[outcome]} ({outcome === null ? flow.results.length : flow.results.filter((result) => result.outcome === outcome).length})
                </Button>
              ))}
            </div>
          )}
        </>
      }
    >
      <PagedList items={shown} label={RESULT_PAGES} resetKey={filter} render={(result) => <ResultRow key={result.node} result={result} />} className="flex flex-col divide-y" />
    </StickyStack>
  )
}

function ResultRow({ result }: { result: NodeResult }) {
  return (
    <li className="flex flex-col gap-1 py-2.5" data-testid="bulk-apply-result" data-node={result.node} data-outcome={result.outcome}>
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-medium break-words"><MachineMark node={result.node} className={INLINE_MARK} />{result.label}</span>
        <StatusPill size="sm" tone={OUTCOME_TONES[result.outcome]} label={OUTCOME_LABELS[result.outcome]} />
        <AppliesBadge applies={result.applies} />
      </div>
      {result.reason && <p className="text-xs text-muted-foreground">{result.reason}</p>}
      {result.items.length > 1 && (
        <ul className="flex flex-col gap-0.5 text-xs">
          {result.items.map((item) => (
            <li key={item.key} className="flex flex-wrap gap-x-2" data-testid="bulk-apply-result-item" data-key={item.key} data-outcome={item.outcome}>
              <span className="font-medium break-all">{item.label}</span>
              <span className="text-muted-foreground">{OUTCOME_LABELS[item.outcome]}</span>
              {result.applies === undefined && <AppliesBadge applies={item.applies} />}
              {item.reason && item.reason !== result.reason && <span className="basis-full text-muted-foreground">{item.reason}</span>}
            </li>
          ))}
        </ul>
      )}
    </li>
  )
}
