import { useState, type ReactNode } from "react"

import { EmptyState } from "#web/components/surfaces/empty-state"
import { Notice } from "#web/components/surfaces/notice"
import { Badge } from "#web/components/ui/badge"
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "#web/components/ui/card"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Switch } from "#web/components/ui/switch"
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { usePageVisible } from "#web/hooks/use-page-visible"
import { EfficiencyCharts } from "#web/usage/efficiency-charts"
import { EfficiencyDetail } from "#web/usage/efficiency-detail"
import { costText, intervalText, numberText, RateCell, Ranged } from "#web/usage/efficiency-parts"
import { StackBody, StackHead, StackRow, StackTable, Td, Th } from "#web/usage/parts"
import { useUsageAddress } from "#web/usage/usage-view"
import { CAPABILITIES, TASK_KINDS, TASK_TYPES, type Capability, type TaskKind, type TaskType } from "@/efficiency/api"
import {
  distribution, filterTasks, groupTasks, judgeTotal, METRICS, readCapabilities, signalOnly, SIZE_BUCKETS, standardize, summarize, type Group, type SizeBucket, type Standardized,
  type Summary,
} from "@/efficiency/model"
import {
  ALL_CAPABILITIES, ALL_SIZES, ALL_TYPES, CAPABILITY, CAPABILITY_LABELS, MEASURED_CAPABILITY, API_PRICE, API_PRICES, awaitingJudge, BY_MODEL, NODE_UNAVAILABLE, CORRECTIONS, COST_PER_SUCCESS, COST_PER_TASK, COVERAGE, FIRST_TRY, groupLabel, INCLUDE_MIXED, INCLUDE_MIXED_DETAIL,
  judgeSpend, judgeUnpriced, KIND_LABELS, LOADING_TASKS, mixedLeftOut, MODEL, NO_MATCHING_TASKS, NO_SIMILAR_WORK, NO_TASKS, SCOPE, SIGNAL_ONLY, SIMILAR_DETAIL, SIMILAR_WORK, SIZE,
  SIZE_LABELS, SUCCESS, TABLE_NOTE, TASKS, TASKS_PER_DOLLAR, TURNS, truncated, TYPE, TYPE_LABELS, unpricedTasks,
} from "@/efficiency/text"
import { EFFICIENCY_UNSUPPORTED, fleetTasks, useEfficiency, type FleetTask } from "@/headless/use-efficiency"
import { baseName } from "@/lib/paths"
import type { NodeId } from "@/lib/node"
import { formatCount, formatShare } from "@/usage/format"
import { DEFAULT_RANGE, RANGES, type Range } from "@/usage/query"
import { ALL_PROJECTS, coverageSummary, PROJECT, RANGE, RANGE_LABELS, RANGE_NAMES } from "@/usage/text"

const ALL = "*"
const DEFAULT_KIND: TaskKind = "main"
const TOGGLE_ITEM = "px-2.5 pointer-coarse:min-h-11"
const COLUMNS = [TASKS, SUCCESS, FIRST_TRY, CORRECTIONS, TURNS, COST_PER_TASK, COST_PER_SUCCESS, TASKS_PER_DOLLAR]
const SIMILAR_COLUMNS = [TASKS, COVERAGE, SUCCESS, FIRST_TRY, CORRECTIONS, COST_PER_TASK, COST_PER_SUCCESS, TASKS_PER_DOLLAR]

interface Compared { group: Group<FleetTask>; summary: Summary }

function Picker<T extends string>({ label, value, all, options, onChange }: { label: string; value: T | null; all: string; options: readonly (readonly [T, string])[]; onChange: (value: T | null) => void }) {
  return (
    <Select value={value ?? ALL} onValueChange={(next) => onChange(next === ALL ? null : next as T)}>
      <SelectTrigger aria-label={label} title={value ?? undefined} size="sm" className="max-w-64 pointer-coarse:min-h-11"><SelectValue /></SelectTrigger>
      <SelectContent>
        <SelectItem value={ALL}>{all}</SelectItem>
        {options.map(([option, text]) => <SelectItem key={option} value={option} title={option}>{text}</SelectItem>)}
      </SelectContent>
    </Select>
  )
}

function Toggle({ label, detail, checked, onChange }: { label: string; detail: string; checked: boolean; onChange: (checked: boolean) => void }) {
  return <label className="flex items-center gap-2 text-sm pointer-coarse:min-h-11" title={detail}><Switch checked={checked} onCheckedChange={onChange} />{label}</label>
}

const tasksPerDollar = (costPerTask: number | null) => costPerTask ? 1 / costPerTask : null

function Cells({ tasks, summary, similar }: { tasks: readonly FleetTask[]; summary: Summary; similar: Standardized | null | undefined }) {
  if (similar === undefined) {
    const turns = distribution(tasks.map(METRICS.turns))
    return <>
      <Td label={SUCCESS}><RateCell rate={summary.success} /></Td>
      <Td label={FIRST_TRY}><RateCell rate={summary.firstTry} /></Td>
      <Td label={CORRECTIONS}>{numberText(summary.correctionsPerTask)}</Td>
      <Td label={TURNS}><Ranged value={numberText(turns?.median ?? null)} interval={turns && intervalText(turns.interval, numberText)} /></Td>
      <Td label={COST_PER_TASK}>{costText(summary.cost.perTask)}</Td>
      <Td label={COST_PER_SUCCESS}>{costText(summary.cost.perSucceeded)}</Td>
      <Td label={TASKS_PER_DOLLAR}>{numberText(summary.cost.tasksPerDollar)}</Td>
    </>
  }
  return <>
    <Td label={COVERAGE}>{formatShare(similar?.coverage ?? 0)}</Td>
    <Td label={SUCCESS}>{formatShare(similar?.success ?? null)}</Td>
    <Td label={FIRST_TRY}>{formatShare(similar?.firstTry ?? null)}</Td>
    <Td label={CORRECTIONS}>{numberText(similar?.correctionsPerTask ?? null)}</Td>
    <Td label={COST_PER_TASK}>{costText(similar?.costPerTask ?? null)}</Td>
    <Td label={COST_PER_SUCCESS}>{costText(similar?.costPerSucceeded ?? null)}</Td>
    <Td label={TASKS_PER_DOLLAR}>{numberText(tasksPerDollar(similar?.costPerTask ?? null))}</Td>
  </>
}

function GroupTable({ compared, standardized, open }: { compared: readonly Compared[]; standardized: Map<string, Standardized | null> | null; open: (key: string) => void }) {
  return (
    <StackTable aria-label={BY_MODEL}>
      <caption className="pb-2 text-left max-sm:block text-xs text-muted-foreground">{standardized ? SIMILAR_DETAIL : TABLE_NOTE}</caption>
      <StackHead><Th numeric={false}>{MODEL}</Th>{(standardized ? SIMILAR_COLUMNS : COLUMNS).map((label) => <Th key={label}>{label}</Th>)}</StackHead>
      <StackBody>{compared.map(({ group, summary }) => (
        <StackRow key={group.key} className="cursor-pointer hover:bg-muted/50" onClick={() => open(group.key)}>
          <Td lead label={MODEL} className="max-w-72 break-words">
            <button type="button" className="text-left font-medium hover:underline" onClick={(event) => { event.stopPropagation(); open(group.key) }}>{groupLabel(group)}</button>
            {summary.subscription && <Badge variant="outline" className="ml-1.5" title={API_PRICES}>{API_PRICE}</Badge>}
          </Td>
          <Td label={TASKS}>{formatCount(summary.n)}</Td>
          <Cells tasks={group.tasks} summary={summary} similar={standardized ? standardized.get(group.key) : undefined} />
        </StackRow>
      ))}</StackBody>
    </StackTable>
  )
}

function Notes({ children }: { children: ReactNode[] }) {
  const shown = children.filter(Boolean)
  return shown.length > 0 && <div className="flex flex-col gap-1 text-xs text-muted-foreground">{shown}</div>
}

/** Tasks by model and effort on every node this server reads, or on `only`: how often each succeeded, at what cost,
 * and with how much work, optionally on the same mix of work. */
export function EfficiencyView({ only }: { only?: NodeId }) {
  const aggregate = only === undefined
  const { search, change } = useUsageAddress()
  const [kind, setKind] = useState<TaskKind>(DEFAULT_KIND)
  const [type, setType] = useState<TaskType | null>(null)
  const [size, setSize] = useState<SizeBucket | null>(null)
  const [capability, setCapability] = useState<Capability | null>(null)
  const [includeMixed, setIncludeMixed] = useState(false)
  const [similar, setSimilar] = useState(false)
  const [selected, select] = useState<string | null>(null)
  const range = search.range ?? DEFAULT_RANGE
  const { nodes, total, error } = useEfficiency(only, usePageVisible(), { range, kind, project: search.project })
  const included = nodes?.filter((row) => row.problem === null) ?? []
  const tasks = fleetTasks(included)
  const capabilities = readCapabilities(tasks)
  const anyMix = filterTasks(tasks, { type, size, capability, includeMixed: true }, capabilities.has)
  const shown = includeMixed ? anyMix : anyMix.filter((t) => !t.mixed)
  const compared = groupTasks(shown).map((group) => ({ group, summary: summarize(group.tasks) }))
  const standardized = similar ? standardize(compared.map(({ group }) => group)) : null
  const open = compared.find(({ group }) => group.key === selected)
  const projects = [...new Set([...tasks.map((t) => t.project), ...(search.project ? [search.project] : [])])].filter(Boolean).sort()
  const judge = judgeTotal(included.flatMap((row) => row.judge ?? []))
  const unpriced = compared.reduce((count, { summary }) => count + summary.unpriced, 0)
  const unsupported = nodes !== null && nodes.length > 0 && nodes.every((row) => row.unsupported)
  return (
    <div className="flex min-w-0 flex-col gap-4" data-testid="efficiency-view">
      <div className="flex flex-wrap items-center gap-2">
        <ToggleGroup type="single" role="radiogroup" aria-label={RANGE} variant="outline" size="sm" spacing={0} value={range} onValueChange={(value) => { if (value) change({ range: value === DEFAULT_RANGE ? undefined : value as Range }) }}>
          {RANGES.map((shownRange) => <ToggleGroupItem key={shownRange} value={shownRange} className={TOGGLE_ITEM} aria-label={RANGE_NAMES[shownRange]} title={RANGE_NAMES[shownRange]}>{RANGE_LABELS[shownRange]}</ToggleGroupItem>)}
        </ToggleGroup>
        <ToggleGroup type="single" role="radiogroup" aria-label={SCOPE} variant="outline" size="sm" spacing={0} value={kind} onValueChange={(value) => { if (value) setKind(value as TaskKind) }}>
          {TASK_KINDS.map((shownKind) => <ToggleGroupItem key={shownKind} value={shownKind} className={TOGGLE_ITEM}>{KIND_LABELS[shownKind]}</ToggleGroupItem>)}
        </ToggleGroup>
        <Picker label={PROJECT} value={search.project ?? null} all={ALL_PROJECTS} options={projects.map((project) => [project, baseName(project)] as const)} onChange={(project) => change({ project: project ?? undefined, worktree: undefined })} />
        <Picker label={TYPE} value={type} all={ALL_TYPES} options={TASK_TYPES.map((shownType) => [shownType, TYPE_LABELS[shownType]] as const)} onChange={setType} />
        <Picker label={SIZE} value={size} all={ALL_SIZES} options={SIZE_BUCKETS.map((bucket) => [bucket, SIZE_LABELS[bucket]] as const)} onChange={setSize} />
        <Picker label={CAPABILITY} value={capability} all={ALL_CAPABILITIES} options={CAPABILITIES.map((shown) => [shown, CAPABILITY_LABELS[shown]] as const)} onChange={setCapability} />
        <Toggle label={INCLUDE_MIXED} detail={INCLUDE_MIXED_DETAIL} checked={includeMixed} onChange={setIncludeMixed} />
        <Toggle label={SIMILAR_WORK} detail={SIMILAR_DETAIL} checked={similar} onChange={setSimilar} />
      </div>
      {error && <Notice tone="danger">{error}</Notice>}
      {!nodes && !error && <p role="status" className="text-muted-foreground">{LOADING_TASKS}</p>}
      {nodes && <div className="rounded-md border px-3 py-2 text-sm text-muted-foreground" data-testid="efficiency-coverage">
        {!total ? NODE_UNAVAILABLE : coverageSummary(included.length, total)}
        {nodes.map((row) => row.problem && <p key={row.node}><strong>{row.label}:</strong> {row.problem}</p>)}
        {included.map((row) => row.truncated && <p key={row.node}>{truncated(row.label)}</p>)}
      </div>}
      {unsupported && <EmptyState compact>{EFFICIENCY_UNSUPPORTED}</EmptyState>}
      {included.length > 0 && !tasks.length && <EmptyState compact>{NO_TASKS}</EmptyState>}
      {tasks.length > 0 && !shown.length && <EmptyState compact>{NO_MATCHING_TASKS}</EmptyState>}
      {signalOnly(tasks) && <Notice tone="info">{SIGNAL_ONLY}</Notice>}
      {compared.length > 0 && <>
        <Card size="sm">
          <CardHeader><CardTitle>{similar ? SIMILAR_WORK : MODEL}</CardTitle>{similar && [...standardized!.values()].every((value) => value === null) && <CardDescription>{NO_SIMILAR_WORK}</CardDescription>}</CardHeader>
          <CardContent className="flex flex-col gap-2 overflow-x-auto">
            <GroupTable compared={compared} standardized={standardized} open={select} />
            <Notes>{[
              !includeMixed && anyMix.length > shown.length && <p key="mixed">{mixedLeftOut(anyMix.length - shown.length)}</p>,
              unpriced > 0 && <p key="unpriced">{unpricedTasks(unpriced)}</p>,
              compared.some(({ summary }) => summary.subscription) && <p key="subscription">{API_PRICES}</p>,
              capability && capabilities.measured.includes(capability) && <p key="measured">{MEASURED_CAPABILITY[capability]}</p>,
            ]}</Notes>
          </CardContent>
        </Card>
        <EfficiencyCharts compared={compared} />
      </>}
      {included.length > 0 && <p className="text-xs text-muted-foreground" data-testid="efficiency-judge">
        {[judgeSpend(judge.turns, judge.cost, judge.tokens), judge.unpriced > 0 && judgeUnpriced(judge.unpriced), judge.awaiting > 0 && awaitingJudge(judge.awaiting)].filter(Boolean).join(" ")}
      </p>}
      {open && <EfficiencyDetail key={open.group.key} group={open.group} summary={open.summary} aggregate={aggregate} capabilities={capabilities} close={() => select(null)} />}
    </div>
  )
}
