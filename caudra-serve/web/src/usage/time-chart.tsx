import { useState } from "react"
import { Bar, BarChart, CartesianGrid, XAxis, YAxis } from "recharts"
import { ChartColumnIcon } from "lucide-react"
import { cn } from "cn"

import { EmptyState } from "#web/components/surfaces/empty-state"
import { Button } from "#web/components/ui/button"
import { Card, CardAction, CardContent, CardHeader, CardTitle } from "#web/components/ui/card"
import { ChartContainer, ChartTooltip, ChartTooltipContent, type ChartConfig } from "#web/components/ui/chart"
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { useReducedMotion } from "#web/hooks/use-reduced-motion"
import { formatMeasure, keyColors, keyLabel, OTHER_COLOR, StackBody, StackHead, StackRow, StackTable, Swatch, Td, Th } from "#web/usage/parts"
import { emptyChart, foldSeries, partValue, type ChartRow, type EmptyChart, type FleetUsage, type SeriesKey } from "@/usage/fleet"
import { bucketLabel, formatPart, fraction, longBucketLabel } from "@/usage/format"
import { SCALES, type Measure, type Payer, type Range, type Scale } from "@/usage/query"
import {
  CHART_CAPPED,
  chartLegend,
  chartSummary,
  chartTitle,
  LEGEND_FILTER_HINT,
  LEGEND_HINT,
  NO_BILLED_USAGE,
  NO_COVERED_USAGE,
  NO_MATCHING_USAGE,
  NO_PRICED_USAGE,
  NO_USAGE,
  OTHER,
  PERIOD,
  RANGE_NAMES,
  SCALE,
  SCALE_DETAILS,
  SCALE_LABELS,
  SHARES_SUMMARY,
  SHOW_EVERY_SERIES,
  TOTAL,
  VIEW_AS_CHART,
  VIEW_AS_TABLE,
} from "@/usage/text"

const OTHER_ID = "other"
/** Other's key among the hidden ones. Series keys are labels, or a node and a label joined by a newline, never a bare newline. */
const OTHER_KEY = "\n"
const STACK = "usage"
/** The narrowest a bar may get before the chart scrolls sideways, as on a phone. */
const BAR_MIN_PX = 10
const CHART_HEIGHT = "h-64"
const Y_AXIS_WIDTH = 64
const TICK_GAP = 16
/** The share scale's axis, held to 0 to 100% even where rounding sums a bar past it. */
const SHARE_AXIS = { domain: [0, 1], ticks: [0, 0.25, 0.5, 0.75, 1], allowDataOverflow: true }
/** How the tooltip shows the keys other than the one under the pointer. */
const DIMMED = "opacity-45"
const EMPTY_TEXT: Record<EmptyChart, string> = { nothing: NO_USAGE, unpriced: NO_PRICED_USAGE, unbilled: NO_BILLED_USAGE, uncovered: NO_COVERED_USAGE }

const seriesId = (index: number) => `k${index}`

/** One stack of the chart: a key of the split, or Other. */
interface Series {
  id: string
  key: string
  label: string
  path?: string
  color: string
  amount: (row: ChartRow) => number
  pick: (() => void) | null
}

interface TimeChartProps {
  data: FleetUsage
  range: Range
  measure: Measure
  payer: Payer
  scale: Scale
  onScale: (scale: Scale) => void
  aggregate: boolean
  filtered: boolean
  /** What clicking `key` does: filter by it, null where nothing filters by it. */
  onPick: (key: SeriesKey) => (() => void) | null
}

/** The measure over time as stacked bars, one colour per key of the split the data was read by and the rest as Other,
 * with a table of the same numbers in its place on request. At the share `scale` each period's visible keys stack to
 * 100%, and a period with nothing visible draws no bar. A legend entry hides or shows its key, and clicking a bar
 * filters by its key. */
export function TimeChart({ data, range, measure, payer, scale, onScale, aggregate, filtered, onPick }: TimeChartProps) {
  const reduced = useReducedMotion()
  const [table, setTable] = useState(false)
  const [hidden, setHidden] = useState<ReadonlySet<string>>(new Set())
  const [hovered, setHovered] = useState<string | null>(null)
  const chart = foldSeries(data.series, partValue(measure, payer))
  const format = formatMeasure(measure)
  const { step, split } = data.series
  const colors = keyColors(split, chart.keys.map((key) => key.key))
  const series: Series[] = [
    ...chart.keys.map((key, index) => ({ id: seriesId(index), key: key.key, label: keyLabel(key, split, aggregate, data.providerNames), path: split === "worktree" ? key.label : undefined, color: colors.get(key.key)!, amount: (row: ChartRow) => row.values[key.key] ?? 0, pick: onPick(key) })),
    ...(chart.folded ? [{ id: OTHER_ID, key: OTHER_KEY, label: OTHER, color: OTHER_COLOR, amount: (row: ChartRow) => row.other, pick: null }] : []),
  ]
  const shown = series.filter((entry) => !hidden.has(entry.key))
  const capped = data.series.points.some((point) => point.other !== null)
  const empty = emptyChart(data.totals, measure, payer)
  const config: ChartConfig = Object.fromEntries(series.map((entry) => [entry.id, { label: entry.label, color: entry.color }]))
  const shares = scale === "share"
  const rows = chart.rows.map((row) => {
    const total = shown.reduce((sum, entry) => sum + entry.amount(row), 0)
    const amounts = Object.fromEntries(series.map((entry) => [entry.id, entry.amount(row)]))
    const bars = shares ? Object.fromEntries(series.map((entry) => [entry.id, fraction(entry.amount(row), total) ?? 0])) : amounts
    return { start: row.start, total, amounts, ...bars }
  })
  const whole = chart.rows.reduce((sum, row) => sum + row.total, 0)
  const total = rows.reduce((sum, row) => sum + row.total, 0)
  const peak = rows.reduce<(typeof rows)[number] | null>((most, row) => (row.total > (most?.total ?? 0) ? row : most), null)
  const title = chartTitle(measure, payer, split)
  const totals = chartSummary(title, RANGE_NAMES[range], format(total), peak === null ? null : `${longBucketLabel(peak.start, step, data.tz)} with ${format(peak.total)}`)
  const summary = shares ? `${totals} ${SHARES_SUMMARY}` : totals
  const toggle = (key: string) =>
    setHidden((previous) => {
      const next = new Set(previous)
      if (!next.delete(key)) next.add(key)
      return next
    })
  return (
    <Card size="sm" data-testid="usage-time-chart">
      <CardHeader>
        <CardTitle>{title}</CardTitle>
        {whole > 0 && (
          <CardAction className="flex flex-wrap items-center justify-end gap-2">
            <ToggleGroup type="single" role="radiogroup" aria-label={SCALE} variant="outline" size="sm" spacing={0} value={scale} onValueChange={(value) => { if (value) onScale(value as Scale) }} data-testid="usage-chart-scale">
              {SCALES.map((option) => (
                <ToggleGroupItem key={option} value={option} className="px-2.5 pointer-coarse:min-h-11" title={SCALE_DETAILS[option]}>
                  {SCALE_LABELS[option]}
                </ToggleGroupItem>
              ))}
            </ToggleGroup>
            <Button size="sm" variant="ghost" className="pointer-coarse:min-h-11" onClick={() => setTable(!table)} data-testid="usage-chart-table-toggle">
              {table ? VIEW_AS_CHART : VIEW_AS_TABLE}
            </Button>
          </CardAction>
        )}
      </CardHeader>
      <CardContent className="flex flex-col gap-3">
        {whole === 0 ? (
          <EmptyState icon={ChartColumnIcon} data-testid="usage-chart-empty">{empty === "nothing" && filtered ? NO_MATCHING_USAGE : EMPTY_TEXT[empty]}</EmptyState>
        ) : table ? (
          <div className="max-h-96 overflow-y-auto">
            <StackTable data-testid="usage-chart-table">
              <StackHead>
                <Th numeric={false}>{PERIOD}</Th>
                {shown.map((entry) => <Th key={entry.id} title={entry.path}>{entry.label}</Th>)}
                <Th>{TOTAL}</Th>
              </StackHead>
              <StackBody>
                {chart.rows.map((row, index) => (
                  <StackRow key={row.start}>
                    <Td lead label={PERIOD}>{longBucketLabel(row.start, step, data.tz)}</Td>
                    {shown.map((entry) => <Td key={entry.id} label={entry.label}>{shares ? formatPart(fraction(entry.amount(row), rows[index]!.total)) : format(entry.amount(row))}</Td>)}
                    <Td label={TOTAL} className="font-medium">{format(rows[index]!.total)}</Td>
                  </StackRow>
                ))}
              </StackBody>
            </StackTable>
          </div>
        ) : (
          <div className="overflow-x-auto">
            <div style={{ minWidth: rows.length * BAR_MIN_PX }}>
              <ChartContainer config={config} role="img" aria-label={summary} className={`aspect-auto ${CHART_HEIGHT} w-full`}>
                <BarChart data={rows} accessibilityLayer={false}>
                  <CartesianGrid vertical={false} />
                  <XAxis dataKey="start" tickLine={false} axisLine={false} minTickGap={TICK_GAP} tickFormatter={(start: number) => bucketLabel(start, step, data.tz)} />
                  <YAxis width={Y_AXIS_WIDTH} tickLine={false} axisLine={false} {...(shares && SHARE_AXIS)} tickFormatter={(value: number) => (shares ? formatPart(value) : format(value))} />
                  <ChartTooltip
                    cursor={false}
                    isAnimationActive={!reduced}
                    content={
                      <ChartTooltipContent
                        labelFormatter={(_, payload) => {
                          const start = (payload[0]?.payload as { start?: number } | undefined)?.start
                          return start === undefined ? null : longBucketLabel(start, step, data.tz)
                        }}
                        formatter={(value, name, item) =>
                          Number(value) === 0 ? null : (
                            <span className={cn("flex flex-1 items-center gap-2 transition-opacity motion-reduce:transition-none", hovered !== null && hovered !== name && DIMMED)} data-testid="usage-tooltip-row">
                              <Swatch color={item.color ?? OTHER_COLOR} />
                              <span className="flex-1 text-muted-foreground">{config[String(name)]?.label}</span>
                              {shares && <span className="font-mono text-muted-foreground tabular-nums">{format((item.payload as (typeof rows)[number]).amounts[String(name)] ?? 0)}</span>}
                              <span className="font-mono font-medium text-foreground tabular-nums">{shares ? formatPart(Number(value)) : format(Number(value))}</span>
                            </span>
                          )
                        }
                      />
                    }
                  />
                  {shown.map((entry) => (
                    <Bar
                      key={entry.id}
                      dataKey={entry.id}
                      stackId={STACK}
                      fill={`var(--color-${entry.id})`}
                      isAnimationActive={!reduced}
                      cursor={entry.pick ? "pointer" : undefined}
                      onClick={entry.pick ?? undefined}
                      onMouseEnter={() => setHovered(entry.id)}
                      onMouseLeave={() => setHovered(null)}
                    />
                  ))}
                </BarChart>
              </ChartContainer>
            </div>
          </div>
        )}
        {whole > 0 && (
          <div className="flex flex-col gap-1">
            <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs">
              <ul aria-label={chartLegend(title)} className="contents" data-testid="usage-chart-legend">
                {series.map((entry) => {
                  const on = !hidden.has(entry.key)
                  return (
                    <li key={entry.id}>
                      <button
                        type="button"
                        aria-pressed={on}
                        className={cn("flex min-h-6 items-center gap-1.5 rounded-sm hover:underline focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11", !on && "text-muted-foreground line-through")}
                        onClick={() => toggle(entry.key)}
                      >
                        <span className={cn("flex", !on && "opacity-30")}>
                          <Swatch color={entry.color} />
                        </span>
                        {entry.label}
                      </button>
                    </li>
                  )
                })}
              </ul>
              {shown.length < series.length && (
                <Button size="xs" variant="ghost" className="pointer-coarse:min-h-11" onClick={() => setHidden(new Set())} data-testid="usage-chart-show-all">
                  {SHOW_EVERY_SERIES}
                </Button>
              )}
            </div>
            <p className="text-xs text-muted-foreground" data-testid="usage-chart-hint">{!table && series.some((entry) => entry.pick !== null) ? LEGEND_FILTER_HINT : LEGEND_HINT}</p>
          </div>
        )}
        {whole > 0 && capped && <p className="text-xs text-muted-foreground" data-testid="usage-chart-capped">{CHART_CAPPED}</p>}
      </CardContent>
    </Card>
  )
}
