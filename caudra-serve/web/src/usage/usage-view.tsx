import { useState } from "react"
import { Link, useRouter, useRouterState } from "@tanstack/react-router"
import { ChevronDownIcon, RefreshCwIcon, XIcon } from "lucide-react"
import { cn } from "cn"

import { Notice } from "#web/components/surfaces/notice"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Card, CardContent, CardHeader, CardTitle } from "#web/components/ui/card"
import { DropdownMenu, DropdownMenuCheckboxItem, DropdownMenuContent, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { usePageVisible } from "#web/hooks/use-page-visible"
import { Breakdowns } from "#web/usage/breakdowns"
import { SessionSheet, TopSessions } from "#web/usage/sessions"
import { TimeChart } from "#web/usage/time-chart"
import { WarmingCard } from "#web/usage/warming"
import { credentialsSources } from "@/credentials/fleet"
import { credentialName, lowestLeft } from "@/credentials/usage"
import { useFleetCredentials } from "@/headless/use-credentials"
import { useUsage } from "@/headless/use-usage"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { hubName, listedNodes, useApp } from "@/store"
import { DIMENSIONS } from "@/usage/api"
import { sliceTokens, USAGE_OFFLINE, type Coverage, type FleetUsage } from "@/usage/fleet"
import { cacheHitRate, deltaPercent, formatCost, formatCount, formatDelta, formatShare } from "@/usage/format"
import { CHART_SPLITS, DEFAULT_MEASURE, DEFAULT_RANGE, DEFAULT_SPLIT, MEASURES, PAYERS, pickFilter, RANGES, shownMeasure, shownPayer, validateUsageSearch, type ChartSplit, type Range, type UsageSearch } from "@/usage/query"
import {
  ALL_NODES,
  ALL_PROJECTS,
  BILLED,
  BREAKDOWN_LABELS,
  cacheHit,
  CLEAR_FILTERS,
  COVERAGE_DETAIL,
  coverageSummary,
  COVERED,
  COVERED_DETAIL,
  CREDENTIALS,
  INCLUDED,
  LOADING_USAGE,
  lowestQuota,
  MEASURE,
  MEASURE_LABELS,
  NODES,
  NOTHING_BEFORE,
  PAYER,
  PAYER_DETAILS,
  PAYER_LABELS,
  PROJECT,
  QUOTA,
  quotaOf,
  RANGE,
  RANGE_LABELS,
  RANGE_NAMES,
  REFRESH,
  removeFilter,
  sinceBefore,
  SPLIT_BY,
  SPLIT_LABELS,
  TOKENS,
  TURNS,
  unpriced,
  UNPRICED_DETAIL,
} from "@/usage/text"

const ALL = "*"
const PERCENT = new Intl.NumberFormat("en", { maximumFractionDigits: 0 })
const TOGGLE_ITEM = "px-2.5 pointer-coarse:min-h-11"

type Change = (changes: Partial<UsageSearch>) => void

/** The usage page's search, and a change of it that leaves the rest of the address, such as the Docs panel, as it is.
 * Each change is a new history entry, so Back shows the view before it. */
function useUsageAddress(): { search: UsageSearch; change: Change } {
  const router = useRouter()
  const raw = useRouterState({ select: (state) => state.location.search })
  const change: Change = (changes) => void router.navigate({ to: ".", search: (previous: Record<string, unknown>) => ({ ...previous, ...changes }) })
  return { search: validateUsageSearch(raw), change }
}

/** The usage of every machine this server reads, or of `only` that one: a toolbar of what to show and filter by,
 * totals against the previous period, a chart over time, breakdowns, the costliest sessions, cache warming, which
 * machines it counts, and the lowest quota left. */
export function UsageView({ only }: { only?: NodeId }) {
  const aggregate = only === undefined
  const { search, change } = useUsageAddress()
  const visible = usePageVisible()
  const { data, busy, error, refresh } = useUsage(search, only, visible)
  const hub = useApp(hubName)
  const listed = useApp(listedNodes)
  const sources = credentialsSources(hub, listed, USAGE_OFFLINE)
  const nodeLabel = (node: NodeId) => sources.find((source) => source.node === node)?.label ?? node.slice(0, 8)
  const range = search.range ?? DEFAULT_RANGE
  const measure = shownMeasure(search)
  const payer = shownPayer(search, data?.totals ?? null)
  const split = search.split ?? DEFAULT_SPLIT
  const filtered = DIMENSIONS.some((dimension) => search[dimension] !== undefined) || (aggregate && search.node !== undefined)
  const pick = (dimension: ChartSplit, key: { label: string; node: NodeId | null }) => {
    const changes = pickFilter(dimension, key, aggregate)
    if (changes !== null) change(changes)
  }
  const pickable = (dimension: ChartSplit) => pickFilter(dimension, { label: "", node: SELF_NODE }, aggregate) !== null
  const sessionNode = search.sessionNode ?? only ?? SELF_NODE
  return (
    <div className="flex flex-col gap-4" data-testid="usage-view">
      <Toolbar search={search} change={change} aggregate={aggregate} data={data} busy={busy} refresh={refresh} sources={sources} nodeLabel={nodeLabel} />
      {error !== null && <Notice tone="danger" data-testid="usage-error">{error}</Notice>}
      {data === null ? (
        <p role="status" className="text-muted-foreground" data-testid="usage-status">{LOADING_USAGE}</p>
      ) : (
        <>
          <CoverageStrip coverage={data.coverage} aggregate={aggregate} />
          <Kpis data={data} range={range} />
          <TimeChart data={data} range={range} measure={measure} payer={payer} split={split} filtered={filtered} onPick={pickable(split) ? (key) => pick(split, key) : null} />
          <Breakdowns
            breakdowns={data.breakdowns}
            measure={measure}
            payer={payer}
            aggregate={aggregate}
            pickable={pickable}
            onPick={pick}
          />
          <TopSessions
            sessions={data.sessions}
            aggregate={aggregate}
            narrowed={DIMENSIONS.some((dimension) => dimension !== "project" && search[dimension] !== undefined)}
            onOpen={(session) => change({ session: session.id, sessionNode: aggregate && session.node !== SELF_NODE ? session.node : undefined })}
          />
          <div className="grid gap-4 md:grid-cols-[2fr_1fr]">
            <WarmingCard warming={data.warming} />
            <QuotaCard only={only} />
          </div>
        </>
      )}
      {search.session !== undefined && (
        <SessionSheet
          key={`${sessionNode} ${search.session}`}
          node={sessionNode}
          id={search.session}
          nodeLabel={aggregate ? nodeLabel(sessionNode) : null}
          onClose={() => change({ session: undefined, sessionNode: undefined })}
        />
      )}
    </div>
  )
}

interface ToolbarProps {
  search: UsageSearch
  change: Change
  aggregate: boolean
  data: FleetUsage | null
  busy: boolean
  refresh: () => void
  sources: { node: NodeId; label: string }[]
  nodeLabel: (node: NodeId) => string
}

/** What the page shows and filters by, which sticks above it as it scrolls, and the filters set as removable chips. */
function Toolbar({ search, change, aggregate, data, busy, refresh, sources, nodeLabel }: ToolbarProps) {
  const measure = shownMeasure(search)
  const split = search.split ?? DEFAULT_SPLIT
  const projects = [...new Set([...(data?.breakdowns.project.rows.map((row) => row.label) ?? []), ...(search.project === undefined ? [] : [search.project])])].filter(Boolean).sort()
  const chosen = search.node ?? sources.map((source) => source.node)
  const chooseNode = (node: NodeId, on: boolean) => {
    const next = sources.map((source) => source.node).filter((shown) => (shown === node ? on : chosen.includes(shown)))
    change({ node: next.length === sources.length || next.length === 0 ? undefined : next })
  }
  const chips = [
    ...DIMENSIONS.flatMap((dimension) => (search[dimension] === undefined ? [] : [{ key: dimension, name: BREAKDOWN_LABELS[dimension], value: search[dimension]!, remove: () => change({ [dimension]: undefined }) }])),
    ...(aggregate ? (search.node ?? []).map((node) => ({ key: node, name: BREAKDOWN_LABELS.node, value: nodeLabel(node), remove: () => chooseNode(node, false) })) : []),
  ]
  return (
    <Sticky className="-mx-4 -my-2 flex flex-col gap-2 px-4 py-2 max-sm:static" data-testid="usage-toolbar">
      <div className="flex flex-wrap items-center gap-2">
        <ToggleGroup type="single" role="radiogroup" aria-label={RANGE} variant="outline" size="sm" spacing={0} value={search.range ?? DEFAULT_RANGE} onValueChange={(value) => { if (value) change({ range: value === DEFAULT_RANGE ? undefined : (value as Range) }) }} data-testid="usage-range">
          {RANGES.map((range) => (
            <ToggleGroupItem key={range} value={range} className={TOGGLE_ITEM} aria-label={RANGE_NAMES[range]} title={RANGE_NAMES[range]}>
              {RANGE_LABELS[range]}
            </ToggleGroupItem>
          ))}
        </ToggleGroup>
        <ToggleGroup type="single" role="radiogroup" aria-label={MEASURE} variant="outline" size="sm" spacing={0} value={measure} onValueChange={(value) => { if (value) change({ measure: value === DEFAULT_MEASURE ? undefined : (value as UsageSearch["measure"]) }) }} data-testid="usage-measure">
          {MEASURES.map((shown) => (
            <ToggleGroupItem key={shown} value={shown} className={TOGGLE_ITEM} disabled={split === "token_type" && shown !== "tokens"}>
              {MEASURE_LABELS[shown]}
            </ToggleGroupItem>
          ))}
        </ToggleGroup>
        {measure === "cost" && (
          <ToggleGroup type="single" role="radiogroup" aria-label={PAYER} variant="outline" size="sm" spacing={0} value={shownPayer(search, data?.totals ?? null)} onValueChange={(value) => { if (value) change({ payer: value as UsageSearch["payer"] }) }} data-testid="usage-payer">
            {PAYERS.map((payer) => (
              <ToggleGroupItem key={payer} value={payer} className={TOGGLE_ITEM} title={PAYER_DETAILS[payer]}>
                {PAYER_LABELS[payer]}
              </ToggleGroupItem>
            ))}
          </ToggleGroup>
        )}
        <Select value={split} onValueChange={(value) => change({ split: value === DEFAULT_SPLIT ? undefined : (value as UsageSearch["split"]) })}>
          <SelectTrigger aria-label={SPLIT_BY} size="sm" className="pointer-coarse:min-h-11" data-testid="usage-split">
            <span className="text-muted-foreground">{SPLIT_BY}</span>
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {CHART_SPLITS.filter((shown) => aggregate || shown !== "node").map((shown) => (
              <SelectItem key={shown} value={shown}>{SPLIT_LABELS[shown]}</SelectItem>
            ))}
          </SelectContent>
        </Select>
        <Select value={search.project ?? ALL} onValueChange={(value) => change({ project: value === ALL ? undefined : value })}>
          <SelectTrigger aria-label={PROJECT} size="sm" className="max-w-64 pointer-coarse:min-h-11" data-testid="usage-project">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value={ALL}>{ALL_PROJECTS}</SelectItem>
            {projects.map((project) => <SelectItem key={project} value={project}>{project}</SelectItem>)}
          </SelectContent>
        </Select>
        {aggregate && sources.length > 1 && (
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" data-testid="usage-nodes">
                {search.node === undefined ? ALL_NODES : `${NODES}: ${search.node.length}`}
                <ChevronDownIcon aria-hidden />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="start">
              {sources.map((source) => (
                <DropdownMenuCheckboxItem
                  key={source.node}
                  checked={chosen.includes(source.node)}
                  disabled={chosen.length === 1 && chosen.includes(source.node)}
                  onSelect={(event) => event.preventDefault()}
                  onCheckedChange={(on) => chooseNode(source.node, on)}
                >
                  {source.label}
                </DropdownMenuCheckboxItem>
              ))}
            </DropdownMenuContent>
          </DropdownMenu>
        )}
        <Button size="sm" variant="outline" className="ml-auto pointer-coarse:min-h-11" disabled={busy} onClick={refresh} data-testid="usage-refresh">
          <RefreshCwIcon className={cn(busy && "animate-spin motion-reduce:animate-none")} />
          {REFRESH}
        </Button>
      </div>
      {chips.length > 0 && (
        <div className="flex flex-wrap items-center gap-1.5" data-testid="usage-filters">
          {chips.map((chip) => (
            <span key={chip.key} className="flex max-w-full items-center gap-1 rounded-full border bg-muted/50 py-0.5 pr-0.5 pl-2.5 text-xs">
              <span className="text-muted-foreground">{chip.name}</span>
              <span className="truncate">{chip.value}</span>
              <Button size="icon-xs" variant="ghost" className="rounded-full pointer-coarse:size-9" aria-label={removeFilter(chip.name, chip.value)} onClick={chip.remove}>
                <XIcon />
              </Button>
            </span>
          ))}
          {chips.length > 1 && (
            <Button size="xs" variant="ghost" className="pointer-coarse:min-h-11" onClick={() => change({ ...Object.fromEntries(DIMENSIONS.map((dimension) => [dimension, undefined])), node: undefined })}>
              {CLEAR_FILTERS}
            </Button>
          )}
        </div>
      )}
    </Sticky>
  )
}

/** Which machines the numbers count. The server page says how many and, on request, why each one left out is;
 * a node's page says only why it is left out. */
function CoverageStrip({ coverage, aggregate }: { coverage: readonly Coverage[]; aggregate: boolean }) {
  const [open, setOpen] = useState(false)
  if (!aggregate) {
    const problem = coverage[0]?.problem
    return problem ? <Notice tone={problem.failed ? "warning" : "info"} data-testid="usage-coverage">{problem.text}</Notice> : null
  }
  const included = coverage.filter((row) => row.problem === null).length
  if (coverage.length <= 1 && included === coverage.length) return null
  return (
    <div className="flex flex-col gap-2 rounded-lg border px-3 py-2 text-sm" data-testid="usage-coverage">
      <button type="button" aria-expanded={open} className="flex items-center gap-2 text-left focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11" onClick={() => setOpen(!open)}>
        <span className="font-medium">{coverageSummary(included, coverage.length)}</span>
        <ChevronDownIcon aria-hidden className={cn("size-4 transition-transform motion-reduce:transition-none", open && "rotate-180")} />
      </button>
      {open && (
        <>
          <p className="text-xs text-muted-foreground">{COVERAGE_DETAIL}</p>
          <ul className="flex flex-col gap-1">
            {coverage.map((row) => (
              <li key={row.node} className="flex flex-wrap gap-x-2" data-testid="usage-coverage-node">
                <Link to="/nodes/$node/usage" params={{ node: row.node }} className="font-medium underline-offset-2 hover:underline">{row.label}</Link>
                <span className={cn("text-muted-foreground", row.problem?.failed && "text-amber-700 dark:text-amber-400")}>{row.problem?.text ?? INCLUDED}</span>
              </li>
            ))}
          </ul>
        </>
      )}
    </div>
  )
}

function Kpi({ title, value, note, detail, current, previous, range, testId }: { title: string; value: string; note?: string | null; detail?: string; current: number; previous: number | null; range: Range; testId: string }) {
  const delta = previous === null ? null : deltaPercent(current, previous)
  return (
    <Card size="sm" className="gap-1" data-testid={testId}>
      <CardHeader>
        <CardTitle className="text-xs font-normal text-muted-foreground" title={detail}>{title}</CardTitle>
      </CardHeader>
      <CardContent className="flex flex-col gap-0.5">
        <span className="text-xl font-semibold tabular-nums" data-testid={`${testId}-value`}>{value}</span>
        {note && <span className="text-xs text-muted-foreground">{note}</span>}
        {previous !== null && (delta !== null || current > 0) && (
          <span className="text-xs text-muted-foreground" data-testid={`${testId}-delta`}>
            {delta === null ? NOTHING_BEFORE : `${formatDelta(delta)} ${sinceBefore(RANGE_NAMES[range])}`}
          </span>
        )}
      </CardContent>
    </Card>
  )
}

/** The range's totals, each against the period before it. A drop in spend is told plainly, neither good nor bad. */
function Kpis({ data, range }: { data: FleetUsage; range: Range }) {
  const { totals, previous } = data
  const turns = totals.priced_turns + totals.unpriced_turns
  return (
    <div className="grid grid-cols-2 gap-3 lg:grid-cols-4" data-testid="usage-kpis">
      <Kpi testId="usage-kpi-billed" title={BILLED} value={formatCost(totals.cost)} current={totals.cost} previous={previous?.cost ?? null} range={range} />
      <Kpi testId="usage-kpi-covered" title={COVERED} detail={COVERED_DETAIL} value={formatCost(totals.subscription_cost)} current={totals.subscription_cost} previous={previous?.subscription_cost ?? null} range={range} />
      <Kpi testId="usage-kpi-tokens" title={TOKENS} value={formatCount(sliceTokens(totals))} note={cacheHit(formatShare(cacheHitRate(totals)))} current={sliceTokens(totals)} previous={previous === null ? null : sliceTokens(previous)} range={range} />
      <Kpi
        testId="usage-kpi-turns"
        title={TURNS}
        detail={totals.unpriced_turns > 0 ? UNPRICED_DETAIL : undefined}
        value={formatCount(turns)}
        note={totals.unpriced_turns > 0 ? unpriced(formatCount(totals.unpriced_turns)) : null}
        current={turns}
        previous={previous === null ? null : previous.priced_turns + previous.unpriced_turns}
        range={range}
      />
    </div>
  )
}

/** The lowest share of quota any credential has left, which links to the Credentials page that shows them all. */
function QuotaCard({ only }: { only?: NodeId }) {
  const { nodes } = useFleetCredentials(true, only)
  const lowest = (nodes ?? [])
    .flatMap((row) => (row.credentials?.providers ?? []).flatMap((provider) => provider.credentials.map((credential) => ({ row, credential }))))
    .reduce<{ node: NodeId; label: string; name: string; left: number } | null>((least, { row, credential }) => {
      const left = lowestLeft([credential])
      return left === null || (least !== null && least.left <= left) ? least : { node: row.node, label: row.label, name: credentialName(credential), left }
    }, null)
  if (lowest === null) return null
  return (
    <Card size="sm" className="self-start" data-testid="usage-quota">
      <CardHeader>
        <CardTitle>{QUOTA}</CardTitle>
      </CardHeader>
      <CardContent className="flex flex-col gap-1">
        <span>{lowestQuota(`${PERCENT.format(lowest.left)}%`)}</span>
        <span className="text-xs text-muted-foreground">{quotaOf(lowest.name, only === undefined ? lowest.label : null)}</span>
        <Link to="/nodes/$node/credentials" params={{ node: lowest.node }} className="text-sm underline underline-offset-2 hover:no-underline">{CREDENTIALS}</Link>
      </CardContent>
    </Card>
  )
}
