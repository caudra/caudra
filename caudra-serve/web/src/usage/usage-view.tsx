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
import { keyLabel } from "#web/usage/parts"
import { TimeChart } from "#web/usage/time-chart"
import { WarmingCard } from "#web/usage/warming"
import { providerAccountsSources } from "@/provider-accounts/fleet"
import { providerAccountName, lowestLeft } from "@/provider-accounts/usage"
import { useFleetProviderAccounts } from "@/headless/use-provider-accounts"
import { useUsage } from "@/headless/use-usage"
import { SELF_NODE, shortNodeId, type NodeId } from "@/lib/node"
import { PROVIDERS } from "@/providers/text"
import { hubName, listedNodes, useApp } from "@/store"
import { DIMENSIONS } from "@/usage/api"
import { sliceTokens, USAGE_OFFLINE, type FleetUsage, type UsageRow } from "@/usage/fleet"
import { cacheHitRate, deltaPercent, formatCost, formatCount, formatDelta, formatPercent, formatShare } from "@/usage/format"
import {
  CHART_SPLITS,
  DEFAULT_MEASURE,
  DEFAULT_RANGE,
  DEFAULT_SCALE,
  DEFAULT_SPLIT,
  DEFAULT_TAB,
  available,
  MEASURES,
  PAYERS,
  pickFilter,
  RANGES,
  scopedSearch,
  shownMeasure,
  shownPayer,
  validateUsageSearch,
  type ChartSplit,
  type Range,
  type UsageSearch,
} from "@/usage/query"
import {
  ALL_NODES,
  ALL_PROJECTS,
  ALL_WORKTREES,
  BILLED,
  BREAKDOWN_LABELS,
  cacheHit,
  CLEAR_FILTERS,
  COVERAGE_DETAIL,
  coverageSummary,
  COVERED,
  COVERED_DETAIL,
  INCLUDED,
  LOADING_USAGE,
  lowestQuota,
  MEASURE,
  MEASURE_LABELS,
  NODES,
  NOTHING_BEFORE,
  NOTHING_READ,
  PAYER,
  PAYER_DETAILS,
  PAYER_LABELS,
  PREVIOUS_PERIOD,
  providerKeyLabel,
  QUOTA,
  quotaOf,
  RANGE,
  RANGE_LABELS,
  RANGE_NAMES,
  REFRESH,
  removeFilter,
  SPLIT_BY,
  SPLIT_LABELS,
  TOKENS,
  TURNS,
  unpriced,
  UNPRICED_DETAIL,
  UPDATING,
} from "@/usage/text"

const ALL = "*"
/** A selected path that isn't in the current breakdown. */
const UNLISTED_PATH = "\n"
const TOGGLE_ITEM = "px-2.5 pointer-coarse:min-h-11"

export type Change = (changes: Partial<UsageSearch>, replace?: boolean) => void

/** The usage page's search, and a change of it that leaves the rest of the address, such as the Docs panel, as it is.
 * Each change is a new history entry, so Back shows the view before it, unless it `replace`s the current one. */
export function useUsageAddress(): { search: UsageSearch; change: Change } {
  const router = useRouter()
  const raw = useRouterState({ select: (state) => state.location.search })
  const change: Change = (changes, replace = false) => void router.navigate({ to: ".", search: (previous: Record<string, unknown>) => scopedSearch({ ...scopedSearch(previous), ...changes }), replace })
  return { search: validateUsageSearch(raw), change }
}

/** The usage of every machine this server reads, or of `only` that one: a toolbar of what to show and filter by,
 * totals against the previous period, a chart over time, breakdowns, the costliest sessions, cache warming, which
 * machines it counts, and the lowest quota left. */
export function UsageView({ only }: { only?: NodeId }) {
  const aggregate = only === undefined
  const { search, change } = useUsageAddress()
  const visible = usePageVisible()
  const { data, busy, error, stale, refresh } = useUsage(search, only, visible)
  const hub = useApp(hubName)
  const listed = useApp(listedNodes)
  const sources = providerAccountsSources(hub, listed, USAGE_OFFLINE)
  const nodeLabel = (node: NodeId) => sources.find((source) => source.node === node)?.label ?? shortNodeId(node)
  const range = search.range ?? DEFAULT_RANGE
  const shownSplit = data?.series.split ?? search.split
  const measure = shownMeasure({ measure: search.measure, split: shownSplit })
  const payer = shownPayer(search, data?.totals ?? null)
  const filtered = DIMENSIONS.some((dimension) => search[dimension] !== undefined) || (aggregate && search.node !== undefined)
  const pickOf = (dimension: ChartSplit, key: Pick<UsageRow, "label" | "node" | "project">) => {
    if (!available(dimension, aggregate, search.project)) return null
    const changes = pickFilter(dimension, key, aggregate)
    return changes === null ? null : () => change(changes)
  }
  const sessionNode = search.sessionNode ?? only ?? SELF_NODE
  const included = data?.coverage.flatMap((row) => (row.problem === null ? [row.node] : [])) ?? []
  return (
    <div className="flex flex-col gap-4" data-testid="usage-view">
      <Toolbar search={search} change={change} aggregate={aggregate} data={data} busy={busy} stale={stale} refresh={refresh} sources={sources} nodeLabel={nodeLabel} />
      {error !== null && <Notice tone="danger" data-testid="usage-error">{error}</Notice>}
      {data === null && error === null && <p role="status" className="text-muted-foreground" data-testid="usage-status">{LOADING_USAGE}</p>}
      {data !== null && (
        <div aria-busy={stale} className={cn("flex flex-col gap-4 transition-opacity motion-reduce:transition-none", stale && "opacity-60")} data-testid="usage-data">
          <CoverageStrip data={data} aggregate={aggregate} />
          {included.length > 0 && (
            <>
              <Kpis data={data} />
              <TimeChart
                key={data.series.split}
                data={data}
                range={range}
                measure={measure}
                payer={payer}
                scale={search.scale ?? DEFAULT_SCALE}
                onScale={(scale) => change({ scale: scale === DEFAULT_SCALE ? undefined : scale }, true)}
                aggregate={aggregate} filtered={filtered} onPick={(key) => pickOf(data.series.split, key)} />
              <Breakdowns
                breakdowns={data.breakdowns}
                providerNames={data.providerNames}
                measure={measure}
                payer={payer}
                aggregate={aggregate}
                tab={search.tab ?? DEFAULT_TAB}
                onTab={(tab) => change({ tab: tab === DEFAULT_TAB ? undefined : tab }, true)}
                pickable={(dimension) => available(dimension, aggregate, search.project)}
                onPick={(dimension, row) => pickOf(dimension, row)?.()}
                onMerged={refresh}
              />
              <TopSessions
                sessions={data.sessions}
                aggregate={aggregate}
                narrowed={DIMENSIONS.some((dimension) => dimension !== "project" && dimension !== "worktree" && search[dimension] !== undefined)}
                onOpen={(session) => change({ session: session.id, sessionNode: aggregate && session.node !== SELF_NODE ? session.node : undefined })}
              />
              <div className="grid gap-4 md:grid-cols-[2fr_1fr]">
                <WarmingCard warming={data.warming} />
                <QuotaCard only={only} active={visible} included={included} />
              </div>
            </>
          )}
        </div>
      )}
      {search.session !== undefined && (
        <SessionSheet
          key={`${sessionNode} ${search.session}`}
          node={sessionNode}
          id={search.session}
          nodeLabel={aggregate ? nodeLabel(sessionNode) : null}
          onClose={() => change({ session: undefined, sessionNode: undefined }, true)}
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
  /** Whether `data` answered another search than the one shown, while that one loads. */
  stale: boolean
  refresh: () => void
  sources: { node: NodeId; label: string }[]
  nodeLabel: (node: NodeId) => string
}

/** Lists every place the report offers rather than its breakdown rows, which the chosen place and the breakdown's cap narrow. */
function PathPicker({ dimension, search, data, aggregate, change }: Pick<ToolbarProps, "search" | "data" | "aggregate" | "change"> & { dimension: "project" | "worktree" }) {
  const options = new Map<string, { key: string; label: string; project: string; node: NodeId; nodeLabel: string }>()
  for (const place of data?.places ?? []) {
    const label = place[dimension]
    if (!label || (dimension === "worktree" && place.project !== search.project) || (aggregate && search.node && !search.node.includes(place.node))) continue
    const key = JSON.stringify([place.node, label])
    options.set(key, { key, label, project: place.project, node: place.node, nodeLabel: place.nodeLabel })
  }
  const rows = [...options.values()].sort((left, right) => left.label.localeCompare(right.label) || left.nodeLabel.localeCompare(right.nodeLabel))
  const path = search[dimension]
  const value = path === undefined ? ALL : rows.find((row) => row.label === path)?.key ?? UNLISTED_PATH
  const pick = (next: string) => {
    if (next === ALL) return change({ [dimension]: undefined })
    const row = rows.find((row) => row.key === next)
    if (row) change(pickFilter(dimension, row, aggregate) ?? {})
  }
  return (
    <Select value={value} onValueChange={pick}>
      <SelectTrigger aria-label={BREAKDOWN_LABELS[dimension]} title={path} size="sm" className="max-w-64 pointer-coarse:min-h-11" data-testid={`usage-${dimension}`}>
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        <SelectItem value={ALL}>{dimension === "project" ? ALL_PROJECTS : ALL_WORKTREES}</SelectItem>
        {value === UNLISTED_PATH && path && <SelectItem value={UNLISTED_PATH}>{keyLabel({ label: path, project: search.project, nodeLabel: null }, dimension, aggregate)}</SelectItem>}
        {rows.map((row) => <SelectItem key={row.key} value={row.key} title={row.label}>{keyLabel(row, dimension, aggregate)}</SelectItem>)}
      </SelectContent>
    </Select>
  )
}

/** What the page shows and filters by, which sticks above it as it scrolls, and the filters set as removable chips. */
function Toolbar({ search, change, aggregate, data, busy, stale, refresh, sources, nodeLabel }: ToolbarProps) {
  const measure = shownMeasure(search)
  const split = search.split ?? DEFAULT_SPLIT
  const chosen = search.node ?? sources.map((source) => source.node)
  const chooseNode = (node: NodeId, on: boolean) => {
    const next = sources.map((source) => source.node).filter((shown) => (shown === node ? on : chosen.includes(shown)))
    change({ node: next.length === sources.length || next.length === 0 ? undefined : next })
  }
  const chips = [
    ...DIMENSIONS.flatMap((dimension) => (search[dimension] === undefined ? [] : [{ key: dimension, name: BREAKDOWN_LABELS[dimension], value: providerKeyLabel(search[dimension]!, dimension, data?.providerNames ?? {}), remove: () => change({ [dimension]: undefined }) }])),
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
          <ToggleGroup type="single" role="radiogroup" aria-label={PAYER} variant="outline" size="sm" spacing={0} value={shownPayer(search, data?.totals ?? null)} onValueChange={(value) => { if (value) change({ payer: value === shownPayer({}, data?.totals ?? null) ? undefined : (value as UsageSearch["payer"]) }) }} data-testid="usage-payer">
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
            {CHART_SPLITS.filter((shown) => available(shown, aggregate, search.project)).map((shown) => (
              <SelectItem key={shown} value={shown}>{SPLIT_LABELS[shown]}</SelectItem>
            ))}
          </SelectContent>
        </Select>
        <PathPicker dimension="project" search={search} data={data} aggregate={aggregate} change={change} />
        {search.project && <PathPicker dimension="worktree" search={search} data={data} aggregate={aggregate} change={change} />}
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
        <div className="ml-auto flex items-center gap-2">
          {stale && <span role="status" className="text-xs text-muted-foreground" data-testid="usage-updating">{UPDATING}</span>}
          <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={busy} onClick={refresh} data-testid="usage-refresh">
            <RefreshCwIcon className={cn(busy && "animate-spin motion-reduce:animate-none")} />
            {REFRESH}
          </Button>
        </div>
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

/** Which machines the numbers count, and whether the server could list them. The server page says how many and, on
 * request or when none answered, why each one left out is; a node's page says only why it is left out. */
function CoverageStrip({ data: { coverage, unlisted }, aggregate }: { data: FleetUsage; aggregate: boolean }) {
  const [open, setOpen] = useState(false)
  const included = coverage.filter((row) => row.problem === null).length
  const listing = unlisted === null ? null : <Notice tone="warning" data-testid="usage-unlisted">{unlisted}</Notice>
  if (coverage.length === 0) return listing ?? <Notice tone="info" data-testid="usage-coverage">{NOTHING_READ}</Notice>
  if (!aggregate) {
    const problem = coverage[0]?.problem
    return (
      <>
        {listing}
        {problem && <Notice tone={problem.failed ? "warning" : "info"} data-testid="usage-coverage">{problem.text}</Notice>}
      </>
    )
  }
  if (coverage.length === 1 && included === 1) return listing
  const expanded = open || included === 0
  return (
    <>
      {listing}
      <div className="flex flex-col gap-2 rounded-lg border px-3 py-2 text-sm" data-testid="usage-coverage">
        <button type="button" aria-expanded={expanded} className="flex items-center gap-2 text-left focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11" onClick={() => setOpen(!expanded)}>
          <span className="font-medium">{coverageSummary(included, coverage.length)}</span>
          <ChevronDownIcon aria-hidden className={cn("size-4 transition-transform motion-reduce:transition-none", expanded && "rotate-180")} />
        </button>
        {expanded && (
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
    </>
  )
}

function Kpi({ title, value, note, detail, current, previous, testId }: { title: string; value: string; note?: string | null; detail?: string; current: number; previous: number | null; testId: string }) {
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
            {delta === null ? NOTHING_BEFORE : `${formatDelta(delta)} ${PREVIOUS_PERIOD}`}
          </span>
        )}
      </CardContent>
    </Card>
  )
}

/** The range's totals, each against the period before it. A drop in spend is told plainly, neither good nor bad. */
function Kpis({ data }: { data: FleetUsage }) {
  const { totals, previous } = data
  const turns = totals.priced_turns + totals.unpriced_turns
  return (
    <div className="grid grid-cols-2 gap-3 lg:grid-cols-4" data-testid="usage-kpis">
      <Kpi testId="usage-kpi-billed" title={BILLED} value={formatCost(totals.cost)} current={totals.cost} previous={previous?.cost ?? null} />
      <Kpi testId="usage-kpi-covered" title={COVERED} detail={COVERED_DETAIL} value={formatCost(totals.subscription_cost)} current={totals.subscription_cost} previous={previous?.subscription_cost ?? null} />
      <Kpi testId="usage-kpi-tokens" title={TOKENS} value={formatCount(sliceTokens(totals))} note={cacheHit(formatShare(cacheHitRate(totals)))} current={sliceTokens(totals)} previous={previous === null ? null : sliceTokens(previous)} />
      <Kpi
        testId="usage-kpi-turns"
        title={TURNS}
        detail={totals.unpriced_turns > 0 ? UNPRICED_DETAIL : undefined}
        value={formatCount(turns)}
        note={totals.unpriced_turns > 0 ? unpriced(formatCount(totals.unpriced_turns)) : null}
        current={turns}
        previous={previous === null ? null : previous.priced_turns + previous.unpriced_turns}
      />
    </div>
  )
}

/** The lowest share of quota any account of the `included` machines has left, read while `active`, which links to
 * the Providers page that shows them all. */
function QuotaCard({ only, active, included }: { only?: NodeId; active: boolean; included: readonly NodeId[] }) {
  const { nodes } = useFleetProviderAccounts(active, only)
  const lowest = (nodes ?? [])
    .filter((row) => included.includes(row.node))
    .flatMap((row) => (row.providerAccounts?.providers ?? []).flatMap((provider) => provider.accounts.map((providerAccount) => ({ row, providerAccount }))))
    .reduce<{ node: NodeId; label: string; name: string; left: number } | null>((least, { row, providerAccount }) => {
      const left = lowestLeft([providerAccount])
      return left === null || (least !== null && least.left <= left) ? least : { node: row.node, label: row.label, name: providerAccountName(providerAccount), left }
    }, null)
  if (lowest === null) return null
  return (
    <Card size="sm" className="self-start" data-testid="usage-quota">
      <CardHeader>
        <CardTitle>{QUOTA}</CardTitle>
      </CardHeader>
      <CardContent className="flex flex-col gap-1">
        <span>{lowestQuota(formatPercent(lowest.left))}</span>
        <span className="text-xs text-muted-foreground">{quotaOf(lowest.name, only === undefined ? lowest.label : null)}</span>
        <Link to="/nodes/$node/providers" params={{ node: lowest.node }} className="text-sm underline underline-offset-2 hover:no-underline">{PROVIDERS}</Link>
      </CardContent>
    </Card>
  )
}
