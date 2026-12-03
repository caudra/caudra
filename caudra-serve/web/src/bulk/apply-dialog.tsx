import { useEffect, useId, useRef, useState, type ReactNode, type RefObject } from "react"
import { SearchIcon } from "lucide-react"

import { Notice } from "#web/components/surfaces/notice"
import { PagedList } from "#web/components/surfaces/pager"
import { StatusPill, type PillTone } from "#web/components/surfaces/status-pill"
import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Dialog, DialogBody, DialogClose, DialogContent, DialogDescription, DialogFooter, DialogHeader } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Label } from "#web/components/ui/label"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { DialogHelpTitle } from "#web/docs/help-button"
import { BACK, CANCEL, DONE, REVIEW, SEARCH_NODES } from "#web/hub-accounts/manage-nodes"
import { writeReceipt } from "#web/bulk/receipt"
import {
  settingOperation,
  strategyOperation,
  strategyText,
  strategyValues,
  valueText,
  type BulkOperation,
  type Fit,
  type NodeRead,
  type ReadyRead,
  type TargetRow,
} from "@/bulk/apply"
import { OUTCOME_LABELS, OUTCOMES, outcomeSummary, type NodeResult, type Outcome } from "@/bulk/outcomes"
import { useBulkApply, useBulkSource, type BulkFlow, type BulkStep, type Progress } from "@/headless/use-bulk-apply"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { matchingNodes, selectAll } from "@/nodes/fleet"
import type { Envelope, SettingField, Stored } from "@/settings/api"
import { APPLIES_LABELS, copyable, fieldLabel, USES_REFERENCE, usesReference } from "@/settings/form"
import { hubName, listedNodes, OFFLINE, ONLINE, useApp } from "@/store"

export const APPLY_SETTING_TITLE = "Apply a setting to nodes"
export const APPLY_STRATEGY_TITLE = "Apply an account strategy to nodes"
export const APPLY_DETAIL = "Caudra reads each node you choose, then saves the change there once. It skips offline nodes and queues nothing for them."
export const RUN_DETAIL = "Caudra reads each node first, then saves the change there once. It skips offline nodes and queues nothing for them."
export const settingDetail = (key: string, after: string) => `Sets ${key} to ${after} on each node you choose.`
export const resetDetail = (key: string) => `Removes ${key} from the caudra.toml of each node you choose, so its default applies there.`
export const strategyDetail = (provider: string) => `Copies how Auto chooses among ${provider} accounts. Pins and account order stay as each node has them.`
export const COPY_FROM = "Copy from"
export const SEARCH_SETTINGS = "Search settings"
export const SETTING = "Setting"
export const PROVIDER = "Provider"
export const NOTHING_TO_COPY = "This node has nothing to copy here. Caudra never copies secrets."
export const LOADING_SOURCE = "Reading the node…"
export const NEXT = "Next"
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
export const ALREADY_SET = "Already set"
export const NOT_ATTEMPTED = "Not attempted"
export const NOTHING_TO_APPLY = "No node needs this change."
export const applyTo = (count: number) => `Apply to ${nodes(count)}`
export const reading = ({ done, total }: Progress) => `Read ${done} of ${nodes(total)}…`
export const writing = ({ done, total }: Progress) => `Saved ${done} of ${nodes(total)}…`
export const STEP_LABELS: Record<BulkStep, string> = { what: "Value", targets: "Nodes", review: "Review", results: "Results" }
const SHEET = "sm:max-w-lg max-sm:h-[calc(100dvh-2rem)]"
const TALL = "pointer-coarse:min-h-11"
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
  /** What to copy, or the kind to choose a value of first. */
  start: BulkOperation | SettingSeed | BulkOperation["kind"]
  /** The nodes chosen when the dialog opens. */
  preset?: readonly NodeId[]
  open: boolean
  onOpenChange: (open: boolean) => void
  /** What gets the keyboard back once the dialog closes. */
  opener: RefObject<HTMLElement | null>
}

/** Copies one node-owned value to many nodes once: choose it, choose the nodes, check what each holds, then read
 * what each node did. */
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
        <DialogBody className="flex flex-col gap-3">
          {flow.step !== "what" && <h3 ref={heading} tabIndex={-1} className="sr-only">{STEP_LABELS[flow.step]}</h3>}
          {flow.step === "what" && <Choose kind={kind} preset={preset ?? []} pick={flow.pick} />}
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
      </DialogContent>
    </Dialog>
  )
}

function operationDetail(operation: BulkOperation): string {
  if (operation.kind === "strategy") return `${strategyDetail(operation.label)} ${RUN_DETAIL}`
  const detail = operation.edit.op === "set" ? settingDetail(operation.key, valueText({ state: "value", value: operation.edit.value }, null)) : resetDetail(operation.key)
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
      const writes = writable(flow).length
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

/** The chosen nodes the review leaves a write for. */
function writable(flow: BulkFlow): ReadyRead[] {
  return flow.targets.flatMap((row) => {
    const read = flow.reads.get(row.id)
    return read?.state === "ready" && (read.fit === "change" || (read.fit === "different" && flow.replace)) ? [read] : []
  })
}

/** The node to copy from, then the setting or provider to copy. */
function Choose({ kind, preset, pick }: { kind: BulkOperation["kind"]; preset: readonly NodeId[]; pick: (operation: BulkOperation) => void }) {
  const hub = useApp(hubName)
  const sources = [{ id: SELF_NODE, label: hub }, ...useApp(listedNodes).filter((node) => node.kind === "remote" && node.revoked_at === null && node.managed === true && node.online)]
  const [source, setSource] = useState<NodeId>(sources.find((node) => !preset.includes(node.id))?.id ?? SELF_NODE)
  const view = useBulkSource(kind, source)
  const id = useId()
  return (
    <>
      <div className="flex flex-col gap-1.5">
        <Label htmlFor={`${id}-source`}>{COPY_FROM}</Label>
        <Select value={source} onValueChange={(chosen) => setSource(chosen as NodeId)}>
          <SelectTrigger id={`${id}-source`} className={`w-full ${TALL}`} data-testid="bulk-apply-source">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {sources.map((node) => <SelectItem key={node.id} value={node.id}>{node.label}</SelectItem>)}
          </SelectContent>
        </Select>
      </div>
      {view.state === "loading" && <p role="status" className="text-muted-foreground">{LOADING_SOURCE}</p>}
      {view.state === "failed" && <Notice tone="danger" role="alert">{view.message}</Notice>}
      {view.state === "settings" && <SettingChoices source={source} view={view} pick={pick} />}
      {view.state === "accounts" && (
        <ChoiceList
          label={PROVIDER}
          choices={view.accounts.providers.map((provider) => ({ id: provider.provider, title: provider.name, detail: strategyText(strategyValues(provider)) }))}
          onPick={(chosen) => {
            const provider = view.accounts.providers.find((listed) => listed.provider === chosen)
            if (provider) pick(strategyOperation(source, provider))
          }}
        />
      )}
    </>
  )
}

function SettingChoices({ source, view, pick }: { source: NodeId; view: Extract<ReturnType<typeof useBulkSource>, { state: "settings" }>; pick: (operation: BulkOperation) => void }) {
  const [query, setQuery] = useState("")
  const fields = view.schema.sections.flatMap((section) => section.tables.flatMap((table) => table.fields.map((field) => ({ section: section.title, field }))))
  const words = query.toLowerCase().split(/\s+/).filter(Boolean)
  const listed = fields.filter(({ field }) => {
    const envelope = view.reply.settings[field.key]
    return (copyable(field, envelope) || usesReference(field, envelope)) && words.every((word) => `${fieldLabel(field)} ${field.key}`.toLowerCase().includes(word))
  })
  return (
    <>
      <SearchBox label={SEARCH_SETTINGS} value={query} onChange={setQuery} testId="bulk-apply-setting-search" />
      <ChoiceList
        label={SETTING}
        choices={listed.map(({ section, field }) => {
          const envelope = view.reply.settings[field.key]
          const refers = usesReference(field, envelope)
          return { id: field.key, title: `${section}: ${fieldLabel(field)}`, detail: refers ? USES_REFERENCE : `${field.key} = ${valueText(envelope?.stored ?? null, field.default_text)}`, disabled: refers }
        })}
        onPick={(key) => {
          const field = fields.find(({ field: shown }) => shown.key === key)?.field
          const envelope = view.reply.settings[key]
          const operation = field && envelope ? settingOperation(source, field, envelope, undefined) : null
          if (operation) pick(operation)
        }}
      />
    </>
  )
}

/** Radio choices of what to copy, and Next to take the chosen one. */
function ChoiceList({ label, choices, onPick }: { label: string; choices: { id: string; title: string; detail: string; disabled?: boolean }[]; onPick: (id: string) => void }) {
  const [chosen, setChosen] = useState<string | null>(null)
  const name = useId()
  if (choices.length === 0) return <p className="text-muted-foreground">{NOTHING_TO_COPY}</p>
  return (
    <>
      <div role="radiogroup" aria-label={label} className="flex flex-col divide-y" data-testid="bulk-apply-choices">
        {choices.map((choice) => (
          <label key={choice.id} className={`flex cursor-pointer items-start gap-2 py-2 text-sm has-disabled:cursor-default has-disabled:opacity-60 ${TALL}`}>
            <input type="radio" name={name} value={choice.id} checked={chosen === choice.id} disabled={choice.disabled} onChange={() => setChosen(choice.id)} className="mt-0.5 size-4 accent-primary" />
            <span className="flex min-w-0 flex-col">
              <span className="font-medium break-words">{choice.title}</span>
              <span className="text-xs break-words text-muted-foreground">{choice.detail}</span>
            </span>
          </label>
        ))}
      </div>
      <Button className={`self-end ${TALL}`} disabled={chosen === null} onClick={() => chosen !== null && onPick(chosen)} data-testid="bulk-apply-next">{NEXT}</Button>
    </>
  )
}

function SearchBox({ label, value, onChange, testId }: { label: string; value: string; onChange: (value: string) => void; testId: string }) {
  return (
    <div className="relative">
      <SearchIcon aria-hidden className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
      <Input type="search" aria-label={label} placeholder={label} value={value} onChange={(event) => onChange(event.target.value)} className={`pl-8 ${TALL}`} data-testid={testId} />
    </div>
  )
}

function Reach({ online }: { online: boolean }) {
  return <StatusPill size="sm" tone={online ? "ok" : "muted"} label={online ? ONLINE : OFFLINE} />
}

/** Every node the value can go to, searchable, each with a box. */
function Targets({ flow }: { flow: BulkFlow }) {
  const id = useId()
  if (flow.rows.length === 0) return <p className="text-muted-foreground">{NO_TARGETS}</p>
  const shown = matchingNodes(flow.rows, flow.query)
  const chosen = shown.filter((row) => flow.chosen.has(row.id)).length
  const all = chosen === 0 ? false : chosen === shown.length ? true : "indeterminate"
  return (
    <>
      <SearchBox label={SEARCH_NODES} value={flow.query} onChange={flow.setQuery} testId="bulk-apply-search" />
      {shown.length > 0 && (
        <div className="flex items-center gap-3 border-b pb-2">
          <Checkbox id={`${id}-all`} checked={all} onCheckedChange={() => flow.chooseAll(shown)} data-testid="bulk-apply-all" />
          <Label htmlFor={`${id}-all`}>{selectAll(shown.length, flow.query.trim() !== "")}</Label>
        </div>
      )}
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
                <Label htmlFor={`${id}-${row.id}`} className="font-medium break-words">{row.label}</Label>
                <Reach online={row.online} />
              </div>
              {row.skip && <p id={`${id}-${row.id}-detail`} className="text-xs text-muted-foreground">{row.skip}</p>}
            </div>
          </li>
        )}
      />
    </>
  )
}

/** What each chosen node holds and would hold, grouped by what the write does to it. */
function Review({ flow }: { flow: BulkFlow }) {
  const id = useId()
  if (flow.progress !== null) return <p className="text-muted-foreground" data-testid="bulk-apply-reading">{reading(flow.progress)}</p>
  const read = flow.targets.flatMap((row) => {
    const answer = flow.reads.get(row.id)
    return answer ? [{ row, read: answer }] : []
  })
  const ready = (fit: Fit) => read.flatMap((entry) => (entry.read.state === "ready" && entry.read.fit === fit ? [{ row: entry.row, read: entry.read }] : []))
  const different = ready("different")
  const changes = [...ready("change"), ...(flow.replace ? different : [])]
  const skipped = read.flatMap((entry) => (entry.read.state === "not_attempted" ? [{ row: entry.row, reason: entry.read.reason }] : []))
  return (
    <>
      {changes.length === 0 && <p className="text-muted-foreground">{NOTHING_TO_APPLY}</p>}
      <Group title={WILL_CHANGE} items={changes} testId="bulk-apply-changes" render={plannedRow} />
      {different.length > 0 && (
        <section aria-labelledby={`${id}-own`} className="flex flex-col gap-1" data-testid="bulk-apply-different">
          <h4 id={`${id}-own`} className="font-medium">{OWN_VALUE} ({different.length})</h4>
          <div className="flex items-center gap-2">
            <Checkbox id={`${id}-replace`} checked={flow.replace} onCheckedChange={(checked) => flow.setReplace(checked === true)} data-testid="bulk-apply-replace" />
            <Label htmlFor={`${id}-replace`}>{REPLACE_DIFFERENT}</Label>
          </div>
          {!flow.replace && <PagedList items={different} label={groupPages(OWN_VALUE)} render={plannedRow} className="flex flex-col divide-y" />}
        </section>
      )}
      <Group title={ALREADY_SET} items={ready("unchanged")} testId="bulk-apply-unchanged" render={plannedRow} />
      <Group
        title={NOT_ATTEMPTED}
        items={skipped}
        testId="bulk-apply-not-attempted"
        render={({ row, reason }) => (
          <li key={row.id} className="flex flex-col gap-0.5 py-2" data-testid="bulk-apply-planned" data-node={row.id}>
            <span className="font-medium break-words">{row.label}</span>
            <span className="text-xs text-muted-foreground">{reason}</span>
          </li>
        )}
      />
    </>
  )
}

/** A titled group of the review, a page at a time, absent while empty. */
function Group<T>({ title, items, testId, render }: { title: string; items: readonly T[]; testId: string; render: (item: T) => ReactNode }) {
  const id = useId()
  if (items.length === 0) return null
  return (
    <section aria-labelledby={id} className="flex flex-col gap-1" data-testid={testId}>
      <h4 id={id} className="font-medium">{title} ({items.length})</h4>
      <PagedList items={items} label={groupPages(title)} render={render} className="flex flex-col divide-y" />
    </section>
  )
}

const plannedRow = ({ row, read }: { row: TargetRow; read: ReadyRead }) => <PlannedRow key={row.id} row={row} read={read} />

/** One node's value now and after, what is in force where that differs, and when a change applies. */
function PlannedRow({ row, read }: { row: TargetRow; read: Extract<NodeRead, { state: "ready" }> }) {
  const { view } = read
  return (
    <li className="flex flex-col gap-1 py-2" data-testid="bulk-apply-planned" data-node={row.id} data-fit={read.fit}>
      <span className="flex flex-wrap items-center gap-2 font-medium break-words">
        {row.label}
        {view.applies !== null && view.applies !== "now" && <Badge variant="outline" className="text-muted-foreground">{APPLIES_LABELS[view.applies]}</Badge>}
      </span>
      <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 text-xs">
        <dt className="text-muted-foreground">{BEFORE}</dt>
        <dd className="break-words" data-testid="bulk-apply-before">{view.before}</dd>
        {read.fit !== "unchanged" && (
          <>
            <dt className="text-muted-foreground">{AFTER}</dt>
            <dd className="break-words">{view.after}</dd>
          </>
        )}
        {view.effective && (
          <>
            <dt className="text-muted-foreground">{IN_FORCE}</dt>
            <dd className="break-words">{view.effective}</dd>
          </>
        )}
      </dl>
    </li>
  )
}

/** What each node did, filterable by outcome. */
function Results({ flow }: { flow: BulkFlow }) {
  const [filter, setFilter] = useState<Outcome | null>(null)
  const present = OUTCOMES.filter((outcome) => flow.results.some((result) => result.outcome === outcome))
  const shown = filter === null ? flow.results : flow.results.filter((result) => result.outcome === filter)
  return (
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
      <PagedList items={shown} label={RESULT_PAGES} resetKey={filter} render={(result) => <ResultRow key={result.node} result={result} />} className="flex flex-col divide-y" />
    </>
  )
}

function ResultRow({ result }: { result: NodeResult }) {
  return (
    <li className="flex flex-col gap-1 py-2.5" data-testid="bulk-apply-result" data-node={result.node} data-outcome={result.outcome}>
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-medium break-words">{result.label}</span>
        <StatusPill size="sm" tone={OUTCOME_TONES[result.outcome]} label={OUTCOME_LABELS[result.outcome]} />
        {result.applies !== undefined && result.applies !== "now" && <Badge variant="outline" className="text-muted-foreground">{APPLIES_LABELS[result.applies]}</Badge>}
      </div>
      {result.reason && <p className="text-xs text-muted-foreground">{result.reason}</p>}
    </li>
  )
}
