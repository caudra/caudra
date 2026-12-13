import { Fragment, useState } from "react"
import { Cell, Pie, PieChart } from "recharts"
import { cn } from "cn"

import { Button } from "#web/components/ui/button"
import { Card, CardContent, CardHeader, CardTitle } from "#web/components/ui/card"
import { ChartContainer, type ChartConfig } from "#web/components/ui/chart"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "#web/components/ui/tabs"
import { useReducedMotion } from "#web/hooks/use-reduced-motion"
import { MergeUsageDialog } from "#web/usage/merge-dialog"
import { keyColors, keyLabel, OTHER_COLOR, StackBody, StackHead, StackRow, StackTable, Td, Th } from "#web/usage/parts"
import type { ProviderNames } from "@/usage/api"
import { CHART_KEYS, rowValue, sliceTokens, type MergedBreakdown, type UsageRow } from "@/usage/fleet"
import { cacheHitRate, formatCost, formatCount, formatShare, toPercent } from "@/usage/format"
import { BREAKDOWNS, DEFAULT_TAB, type BreakdownKey, type Measure, type Payer } from "@/usage/query"
import { BILLED, BREAKDOWN_LABELS, BREAKDOWNS_TITLE, CACHE_HIT, CACHE_HIT_DETAIL, CAPPED, COVERED_SHORT, MERGE_INTO, NAME, nestedUnder, OTHER, providerKeyLabel, SHARE, shareOf, shareSummary, SHOW_FEWER, showAll, TOKENS, TURNS } from "@/usage/text"

const FIRST_ROWS = 8
const DONUT_PX = 128
const DONUT_INNER = 36
const DONUT_OUTER = 60
/** Other's donut slice key. Row keys are labels, or a node and a label joined by a newline, never a bare newline. */
const OTHER_KEY = "\n"

interface BreakdownsProps {
  breakdowns: Record<BreakdownKey, MergedBreakdown>
  providerNames: ProviderNames
  measure: Measure
  payer: Payer
  aggregate: boolean
  tab: BreakdownKey
  onTab: (tab: BreakdownKey) => void
  /** What filters by a row when the reader clicks it, null where nothing filters by it. */
  onPick: (dimension: BreakdownKey, row: UsageRow) => (() => void) | null
  pickable: (dimension: BreakdownKey) => boolean
  /** Hears each merge of a row's usage into a current name. */
  onMerged: () => void
}

/** A tab for each breakdown: the share of the measure each row holds, its billed and covered spend side by side, its
 * tokens, cache hits and turns, and a donut of the largest shares. Clicking a row filters by it. */
export function Breakdowns({ breakdowns, providerNames, measure, payer, aggregate, tab, onTab, onPick, pickable, onMerged }: BreakdownsProps) {
  const tabs = BREAKDOWNS.filter(pickable)
  const [merging, setMerging] = useState<{ row: UsageRow; dimension: BreakdownKey } | null>(null)
  return (
    <Card size="sm" data-testid="usage-breakdowns">
      <CardHeader>
        <CardTitle>{BREAKDOWNS_TITLE}</CardTitle>
      </CardHeader>
      <CardContent>
        <Tabs value={tabs.includes(tab) ? tab : DEFAULT_TAB} onValueChange={(value) => onTab(value as BreakdownKey)}>
          <div className="overflow-x-auto">
            <TabsList>
              {tabs.map((key) => (
                <TabsTrigger key={key} value={key} className="pointer-coarse:min-h-11" data-testid={`usage-breakdown-tab-${key}`}>
                  {BREAKDOWN_LABELS[key]}
                </TabsTrigger>
              ))}
            </TabsList>
          </div>
          {tabs.map((key) => (
            <TabsContent key={key} value={key}>
              <BreakdownTable dimension={key} breakdown={breakdowns[key]} names={providerNames} measure={measure} payer={payer} aggregate={aggregate} onPick={pickable(key) ? (row) => onPick(key, row) : null} onMerge={(row) => setMerging({ row, dimension: key })} />
            </TabsContent>
          ))}
        </Tabs>
        <MergeUsageDialog row={merging?.row ?? null} dimension={merging?.dimension ?? DEFAULT_TAB} names={providerNames} close={() => setMerging(null)} done={onMerged} />
      </CardContent>
    </Card>
  )
}

/** A row's name: a project's path with its machine's name on the server page. */
function RowName({ row, aggregate, dimension, names }: { row: UsageRow; aggregate: boolean; dimension: BreakdownKey; names: ProviderNames }) {
  return (
    <span className="flex min-w-0 flex-col">
      <span className="truncate" title={row.label}>{keyLabel(row, dimension, false, names)}</span>
      {aggregate && row.nodeLabel !== null && row.key !== row.node && <span className="truncate text-xs text-muted-foreground">{row.nodeLabel}</span>}
    </span>
  )
}

function BreakdownTable({ dimension, breakdown, names, measure, payer, aggregate, onPick, onMerge }: { dimension: BreakdownKey; breakdown: MergedBreakdown; names: ProviderNames; measure: Measure; payer: Payer; aggregate: boolean; onPick: ((row: UsageRow) => (() => void) | null) | null; onMerge: (row: UsageRow) => void }) {
  const reduced = useReducedMotion()
  const [all, setAll] = useState(false)
  const value = rowValue(measure, payer)
  const total = breakdown.rows.reduce((sum, row) => sum + value(row), breakdown.other === null ? 0 : value(breakdown.other))
  const shares = [...breakdown.rows].sort((left, right) => value(right) - value(left))
  const colours = keyColors(dimension, shares.slice(0, CHART_KEYS).map((row) => row.key))
  const rest = shares.slice(CHART_KEYS).reduce((sum, row) => sum + value(row), breakdown.other === null ? 0 : value(breakdown.other))
  const donut = [
    ...shares.slice(0, CHART_KEYS).filter((row) => value(row) > 0).map((row) => ({ key: row.key, label: providerKeyLabel(row.label, dimension, names) || OTHER, value: value(row), fill: colours.get(row.key)! })),
    ...(rest > 0 ? [{ key: OTHER_KEY, label: OTHER, value: rest, fill: OTHER_COLOR }] : []),
  ]
  const whole = all || breakdown.rows.length <= FIRST_ROWS
  const shown = whole ? breakdown.rows : breakdown.rows.slice(0, FIRST_ROWS)
  const share = (row: Parameters<typeof value>[0]) => (total === 0 ? null : value(row) / total)
  const name = BREAKDOWN_LABELS[dimension]
  const top = shares[0]
  const cells = (row: Omit<UsageRow, "key" | "label" | "node" | "nodeLabel">, colour: string) => (
    <>
      <Td label={SHARE} className="w-40 max-sm:w-auto">
        <span className="flex items-center justify-end gap-2 max-sm:justify-start">
          <span aria-hidden className="h-1.5 w-20 overflow-hidden rounded-full bg-muted">
            <span className="block h-full rounded-full" style={{ width: `${toPercent(share(row) ?? 0)}%`, background: colour }} />
          </span>
          <span className="w-9 text-right">{formatShare(share(row))}</span>
        </span>
      </Td>
      <Td label={BILLED}>{formatCost(row.cost)}</Td>
      <Td label={COVERED_SHORT}>{formatCost(row.subscription_cost)}</Td>
      <Td label={TOKENS}>{formatCount(sliceTokens(row))}</Td>
      <Td label={CACHE_HIT}>{formatShare(cacheHitRate(row))}</Td>
      <Td label={TURNS}>{formatCount(row.turns)}</Td>
    </>
  )
  /** A row, or an endpoint `parent` nests, indented beneath it in its colour. */
  const line = (row: UsageRow, parent: UsageRow | null) => {
    const pick = onPick?.(row) ?? null
    return (
      <StackRow key={parent === null ? row.key : `${parent.key}${OTHER_KEY}${row.key}`} className={pick ? "cursor-pointer hover:bg-muted/50" : undefined} onClick={pick ?? undefined} data-testid={parent === null ? "usage-breakdown-row" : "usage-breakdown-endpoint"}>
        <Td lead label={NAME} className={cn("max-w-80", parent !== null && "ps-6")}>
          <span className="flex min-w-0 items-start gap-1.5">
            {parent !== null && <span aria-hidden className="text-muted-foreground">›</span>}
            {pick ? (
              <button type="button" className="block min-w-0 max-w-full text-left focus-visible:outline-2 focus-visible:outline-ring" onClick={(event) => { event.stopPropagation(); pick() }}>
                <RowName row={row} aggregate={aggregate} dimension={dimension} names={names} />
                {parent !== null && <span className="sr-only">{nestedUnder(providerKeyLabel(parent.label, dimension, names))}</span>}
              </button>
            ) : (
              <span className="min-w-0">
                <RowName row={row} aggregate={aggregate} dimension={dimension} names={names} />
                {parent !== null && <span className="sr-only">{nestedUnder(providerKeyLabel(parent.label, dimension, names))}</span>}
              </span>
            )}
          </span>
          {row.staleOn !== undefined && (
            <Button size="xs" variant="outline" className="mt-1 pointer-coarse:min-h-11" onClick={(event) => { event.stopPropagation(); onMerge(row) }} data-testid="usage-merge-row">
              {MERGE_INTO}
            </Button>
          )}
        </Td>
        {cells(row, colours.get((parent ?? row).key) ?? OTHER_COLOR)}
      </StackRow>
    )
  }
  if (breakdown.rows.length === 0 && breakdown.other === null) return null
  return (
    <div className="flex gap-4 pt-2 max-md:flex-col" data-testid={`usage-breakdown-${dimension}`}>
      {donut.length > 0 && (
        <ChartContainer
          config={{} satisfies ChartConfig}
          role="img"
          aria-label={shareSummary(name, top === undefined || total === 0 ? null : shareOf(providerKeyLabel(top.label, dimension, names) || OTHER, formatShare(share(top))))}
          className="aspect-square shrink-0 self-center"
          style={{ width: DONUT_PX }}
          initialDimension={{ width: DONUT_PX, height: DONUT_PX }}
        >
          <PieChart>
            <Pie data={donut} dataKey="value" nameKey="label" innerRadius={DONUT_INNER} outerRadius={DONUT_OUTER} strokeWidth={1} isAnimationActive={!reduced}>
              {donut.map((slice) => <Cell key={slice.key} fill={slice.fill} />)}
            </Pie>
          </PieChart>
        </ChartContainer>
      )}
      <div className="min-w-0 flex-1">
        <StackTable>
          <StackHead>
            <Th numeric={false}>{NAME}</Th>
            <Th>{SHARE}</Th>
            <Th>{BILLED}</Th>
            <Th>{COVERED_SHORT}</Th>
            <Th>{TOKENS}</Th>
            <Th title={CACHE_HIT_DETAIL}>{CACHE_HIT}</Th>
            <Th>{TURNS}</Th>
          </StackHead>
          <StackBody>
            {shown.map((row) => (
              <Fragment key={row.key}>
                {line(row, null)}
                {row.endpoints?.map((endpoint) => line(endpoint, row))}
              </Fragment>
            ))}
            {whole && breakdown.other !== null && (
              <StackRow>
                <Td lead label={NAME} className="text-muted-foreground">{OTHER}</Td>
                {cells(breakdown.other, OTHER_COLOR)}
              </StackRow>
            )}
          </StackBody>
        </StackTable>
        {breakdown.other !== null && <p className="mt-1 text-xs text-muted-foreground" data-testid="usage-breakdown-capped">{CAPPED}</p>}
        {breakdown.rows.length > FIRST_ROWS && (
          <Button size="sm" variant="ghost" className="mt-1 pointer-coarse:min-h-11" onClick={() => setAll(!all)} data-testid="usage-breakdown-show-all">
            {all ? SHOW_FEWER : showAll(breakdown.rows.length)}
          </Button>
        )}
      </div>
    </div>
  )
}
