import { useState } from "react"
import { Bar, BarChart, CartesianGrid, XAxis, YAxis } from "recharts"
import { ChartColumnIcon } from "lucide-react"

import { EmptyState } from "#web/components/surfaces/empty-state"
import { Button } from "#web/components/ui/button"
import { Card, CardAction, CardContent, CardHeader, CardTitle } from "#web/components/ui/card"
import { ChartContainer, ChartTooltip, ChartTooltipContent, type ChartConfig } from "#web/components/ui/chart"
import { useReducedMotion } from "#web/hooks/use-reduced-motion"
import { formatMeasure, keyLabel, OTHER_COLOR, seriesColor, StackBody, StackHead, StackRow, StackTable, Swatch, Td, Th } from "#web/usage/parts"
import { foldSeries, partValue, type FleetUsage, type SeriesKey } from "@/usage/fleet"
import { bucketLabel, longBucketLabel } from "@/usage/format"
import type { ChartSplit, Measure, Payer, Range } from "@/usage/query"
import { chartSummary, MEASURE_LABELS, NO_MATCHING_USAGE, NO_USAGE, OTHER, PAYER_LABELS, RANGE_NAMES, SPLIT_LABELS, VIEW_AS_CHART, VIEW_AS_TABLE } from "@/usage/text"

const OTHER_ID = "other"
const STACK = "usage"
/** The narrowest a bar may get before the chart scrolls sideways, as on a phone. */
const BAR_MIN_PX = 10
const CHART_HEIGHT = "h-64"
const Y_AXIS_WIDTH = 64
const TICK_GAP = 16
const TOTAL = "Total"
const BUCKET = "Period"

const seriesId = (index: number) => `k${index}`

interface TimeChartProps {
  data: FleetUsage
  range: Range
  measure: Measure
  payer: Payer
  split: ChartSplit
  filtered: boolean
  /** Filters by a key the reader clicked, null where nothing filters by the split. */
  onPick: ((key: SeriesKey) => void) | null
}

/** The measure over time as stacked bars, one colour per key of the split and the rest as Other, with a table of the
 * same numbers in its place on request. Clicking a bar or a legend entry filters by its key. */
export function TimeChart({ data, range, measure, payer, split, filtered, onPick }: TimeChartProps) {
  const reduced = useReducedMotion()
  const [table, setTable] = useState(false)
  const chart = foldSeries(data.series, partValue(measure, payer))
  const format = formatMeasure(measure)
  const { step } = data.series
  const labels = chart.keys.map((key) => keyLabel(key, split))
  const config: ChartConfig = Object.fromEntries([
    ...chart.keys.map((_, index) => [seriesId(index), { label: labels[index], color: seriesColor(index) }]),
    [OTHER_ID, { label: OTHER, color: OTHER_COLOR }],
  ])
  const rows = chart.rows.map((row) => ({ start: row.start, [OTHER_ID]: row.other, ...Object.fromEntries(chart.keys.map((key, index) => [seriesId(index), row.values[key.key] ?? 0])) }))
  const total = chart.rows.reduce((sum, row) => sum + row.total, 0)
  const peak = chart.rows.reduce<(typeof chart.rows)[number] | null>((most, row) => (row.total > (most?.total ?? 0) ? row : most), null)
  const title = `${MEASURE_LABELS[measure]}${measure === "cost" ? ` (${PAYER_LABELS[payer].toLowerCase()})` : ""} by ${SPLIT_LABELS[split].toLowerCase()}`
  const summary = chartSummary(title, RANGE_NAMES[range], format(total), peak === null ? null : `${longBucketLabel(peak.start, step, data.tz)} with ${format(peak.total)}`)
  return (
    <Card size="sm" data-testid="usage-time-chart">
      <CardHeader>
        <CardTitle>{title}</CardTitle>
        {total > 0 && (
          <CardAction>
            <Button size="sm" variant="ghost" className="pointer-coarse:min-h-11" aria-pressed={table} onClick={() => setTable(!table)} data-testid="usage-chart-table-toggle">
              {table ? VIEW_AS_CHART : VIEW_AS_TABLE}
            </Button>
          </CardAction>
        )}
      </CardHeader>
      <CardContent className="flex flex-col gap-3">
        {total === 0 ? (
          <EmptyState icon={ChartColumnIcon} data-testid="usage-chart-empty">{filtered ? NO_MATCHING_USAGE : NO_USAGE}</EmptyState>
        ) : table ? (
          <div className="max-h-96 overflow-y-auto">
            <StackTable data-testid="usage-chart-table">
              <StackHead>
                <Th numeric={false}>{BUCKET}</Th>
                {labels.map((label) => <Th key={label}>{label}</Th>)}
                {chart.folded && <Th>{OTHER}</Th>}
                <Th>{TOTAL}</Th>
              </StackHead>
              <StackBody>
                {chart.rows.map((row) => (
                  <StackRow key={row.start}>
                    <Td lead label={BUCKET}>{longBucketLabel(row.start, step, data.tz)}</Td>
                    {chart.keys.map((key, index) => <Td key={key.key} label={labels[index]!}>{format(row.values[key.key] ?? 0)}</Td>)}
                    {chart.folded && <Td label={OTHER}>{format(row.other)}</Td>}
                    <Td label={TOTAL} className="font-medium">{format(row.total)}</Td>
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
                  <YAxis width={Y_AXIS_WIDTH} tickLine={false} axisLine={false} tickFormatter={(value: number) => format(value)} />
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
                            <>
                              <Swatch color={item.color ?? OTHER_COLOR} />
                              <span className="flex-1 text-muted-foreground">{config[String(name)]?.label}</span>
                              <span className="font-mono font-medium text-foreground tabular-nums">{format(Number(value))}</span>
                            </>
                          )
                        }
                      />
                    }
                  />
                  {chart.keys.map((key, index) => (
                    <Bar
                      key={key.key}
                      dataKey={seriesId(index)}
                      stackId={STACK}
                      fill={`var(--color-${seriesId(index)})`}
                      isAnimationActive={!reduced}
                      cursor={onPick ? "pointer" : undefined}
                      onClick={onPick ? () => onPick(key) : undefined}
                    />
                  ))}
                  {chart.folded && <Bar dataKey={OTHER_ID} stackId={STACK} fill={`var(--color-${OTHER_ID})`} isAnimationActive={!reduced} />}
                </BarChart>
              </ChartContainer>
            </div>
          </div>
        )}
        {total > 0 && (
          <ul aria-label={`${title} legend`} className="flex flex-wrap gap-x-3 gap-y-1 text-xs" data-testid="usage-chart-legend">
            {chart.keys.map((key, index) => (
              <li key={key.key}>
                {onPick ? (
                  <button type="button" className="flex min-h-6 items-center gap-1.5 rounded-sm hover:underline focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11" onClick={() => onPick(key)}>
                    <Swatch color={seriesColor(index)} />
                    {labels[index]}
                    {key.nodeLabel !== null && split === "project" && <span className="text-muted-foreground">{key.nodeLabel}</span>}
                  </button>
                ) : (
                  <span className="flex min-h-6 items-center gap-1.5"><Swatch color={seriesColor(index)} />{labels[index]}</span>
                )}
              </li>
            ))}
            {chart.folded && <li className="flex min-h-6 items-center gap-1.5 text-muted-foreground"><Swatch color={OTHER_COLOR} />{OTHER}</li>}
          </ul>
        )}
      </CardContent>
    </Card>
  )
}
