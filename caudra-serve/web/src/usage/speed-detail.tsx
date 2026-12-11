import { useEffect, useEffectEvent, useState, type ReactElement, type ReactNode } from "react"
import { Area, Bar, CartesianGrid, ComposedChart, Line, LineChart, Scatter, XAxis, YAxis } from "recharts"

import { Button } from "#web/components/ui/button"
import { ChartContainer, ChartTooltip, ChartTooltipContent, chartNumber } from "#web/components/ui/chart"
import { Sheet, SheetBody, SheetContent, SheetDescription, SheetFooter, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { Notice } from "#web/components/surfaces/notice"
import { Refused } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import type { NodeId } from "@/lib/node"
import { Confidence, duration, durationRange, rate, rateRange, spreadText } from "#web/usage/speed-parts"
import type { SpeedDetailReport, SpeedEndpoint, SpeedInterval, SpeedPoint } from "@/speed/api"
import { dailyMedians, decodeBand, decodeTps, deliverySpan, firstTokenBins, median, MIN_INTERVAL_SAMPLES, precision, SHORT_SPAN_S, spreadCoverage, ttft, ttftBand } from "@/speed/model"
import { useApp } from "@/store"

const CHART = { observed: { color: "var(--usage-1)" }, estimate: { color: "var(--usage-2)" } }
const BAND = "80% interval"
const DECODE = "Decode (tok/s)"
const FIRST = "First token (s)"
const LATENCY = "Latency (s)"
const CURVE_STEPS = 32
const compact = new Intl.NumberFormat(undefined, { notation: "compact" }).format
const date = (day: number) => new Date(day).toLocaleDateString()

interface XY { x: number; y: number }
interface Estimated extends XY { band: [number, number] | null }
function curve(max: number, predict: (x: number) => number | null, interval: (x: number) => SpeedInterval | null): Estimated[] {
  return Array.from({ length: CURVE_STEPS + 1 }, (_, i) => i * max / CURVE_STEPS).flatMap((x) => {
    const y = predict(x)
    const range = interval(x)
    return y === null || !Number.isFinite(y) ? [] : [{ x, y, band: range && Number.isFinite(range.high) && Number.isFinite(range.low) ? [range.low, range.high] : null }]
  })
}

interface PlotProps {
  title: string
  note: string
  table: boolean
  columns: string[]
  rows: (string | number | null)[][]
  children: ReactElement
}

function Plot({ title, note, table, columns, rows, children }: PlotProps) {
  return <section aria-label={title} className="min-w-0 space-y-2">
    <h3 className="text-sm font-semibold">{title}</h3>
    <p className="text-xs text-muted-foreground">{note}</p>
    {!rows.length ? <p className="text-sm text-muted-foreground">No measurements yet.</p> : table ? (
      <div role="region" aria-label={`${title} data`} tabIndex={0} className="max-h-60 max-w-full overflow-auto">
        <table aria-label={title} className="w-full text-left text-xs tabular-nums">
          <thead><tr>{columns.map((col) => <th scope="col" key={col}>{col}</th>)}</tr></thead>
          <tbody>{rows.map((row, i) => <tr key={i}>{row.map((v, j) => <td key={j}>{typeof v === "number" ? chartNumber(v) : v ?? "—"}</td>)}</tr>)}</tbody>
        </table>
      </div>
    ) : <ChartContainer aria-label={title} className="h-44 w-full" config={CHART}>{children}</ChartContainer>}
  </section>
}

const SPANS = {
  short: { name: `Short (<${SHORT_SPAN_S} s)`, shape: "diamond", color: "var(--usage-4)" },
  unknown: { name: "Span unavailable", shape: "cross", color: "var(--muted-foreground)" },
  sustained: { name: `Sustained (≥${SHORT_SPAN_S} s)`, shape: "circle", color: "var(--usage-1)" },
} as const
interface DecodePoint extends XY { group: keyof typeof SPANS; span: number | null }

function ScatterPlot({ title, x, y, points = [], decode, line, note, lineName = "Estimate", bandName = BAND, table }: {
  title: string; x: string; y: string; points?: XY[]; decode?: DecodePoint[]; line: Estimated[]; note: string; lineName?: string; bandName?: string; table: boolean
}) {
  const banded = line.some((p) => p.band)
  const magnitudes = [...(decode ?? []).map((p) => p.y), ...line.flatMap((p) => [p.y, ...(p.band ?? [])])].filter((v) => v > 0 && Number.isFinite(v))
  const min = magnitudes.length ? Math.floor(Math.log10(Math.min(...magnitudes))) : 0
  const max = Math.max(min + 1, magnitudes.length ? Math.ceil(Math.log10(Math.max(...magnitudes))) : 1)
  const ticks = Array.from({ length: max - min + 1 }, (_, i) => 10 ** (min + i))
  const columns = [x, y, "Series", ...(decode ? ["Visible span (s)"] : []), ...(banded ? [`${bandName} low`, `${bandName} high`] : [])]
  const blankBand = banded ? [null, null] : []
  return <Plot title={title} note={note} table={table} columns={columns}
    rows={[...points.map((p) => [p.x, p.y, "Measured", ...blankBand]), ...(decode ?? []).map((p) => [p.x, p.y, SPANS[p.group].name, p.span, ...blankBand]),
      ...line.map((p) => [p.x, p.y, lineName, ...(decode ? [null] : []), ...(banded ? p.band ?? blankBand : [])])]}>
    <ComposedChart data={line} margin={{ top: 8, right: 12, bottom: 4, left: 0 }}>
      <CartesianGrid vertical={false} />
      <XAxis type="number" dataKey="x" name={x} tickFormatter={compact} />
      <YAxis type="number" name={y} tickFormatter={compact} width={44} {...(decode && { scale: "log" as const, domain: [ticks[0]!, ticks.at(-1)!], ticks })} />
      <ChartTooltip content={<ChartTooltipContent />} />
      {banded && <Area dataKey="band" name={bandName} stroke="none" fill="var(--color-estimate)" fillOpacity={0.2} isAnimationActive={false} />}
      <Line dataKey="y" name={lineName} stroke="var(--color-estimate)" strokeWidth={2} dot={false} isAnimationActive={false} />
      {points.length > 0 && <Scatter data={points} dataKey="y" name="Measured" fill="var(--color-observed)" fillOpacity={0.65} isAnimationActive={false} />}
      {decode && (Object.keys(SPANS) as (keyof typeof SPANS)[]).map((group) => {
        const { name, shape, color } = SPANS[group]
        return <Scatter key={group} data={decode.filter((p) => p.group === group)} dataKey="y" name={name} shape={shape} fill={color} fillOpacity={0.8} isAnimationActive={false} />
      })}
    </ComposedChart>
  </Plot>
}

function ObservedFirstToken({ points, table }: { points: SpeedPoint[]; table: boolean }) {
  const bins = firstTokenBins(points)
  const groups = { without: "Without reported reasoning", with: "With reported reasoning", unknown: "Reasoning count unavailable" }
  return <section aria-label="Time to first token" className="space-y-4">
    <h3 className="text-sm font-semibold">Time to first token</h3>
    <p className="text-xs text-muted-foreground">Dots show observed medians in seconds; bars span the 10th to 90th percentiles. Bins with fewer than {MIN_INTERVAL_SAMPLES} timed responses have a gap.</p>
    {(Object.keys(groups) as (keyof typeof groups)[]).map((group) => {
      if (group === "unknown" && !bins.some((bin) => bin.unknown.count)) return null
      const data = bins.map(({ low, end, [group]: summary }) => ({ ...summary, bin: `${low.toLocaleString()}–${(end - 1).toLocaleString()}`, tick: `${compact(low)} (${summary.count})` }))
      return <Plot key={group} title={groups[group]} table={table} note="Uncached input tokens, grouped by bin. Tick labels give the lower bound and response count."
        columns={["Uncached input (tokens)", "Responses", "Median (s)", "p10 (s)", "p90 (s)"]}
        rows={data.map((d) => [d.bin, d.count, d.median, d.range?.[0] ?? null, d.range?.[1] ?? null])}>
        <ComposedChart data={data} margin={{ top: 8, right: 12, bottom: 4, left: 0 }}>
          <CartesianGrid vertical={false} /><XAxis dataKey="tick" minTickGap={12} /><YAxis width={40} tickFormatter={compact} />
          <ChartTooltip content={<ChartTooltipContent />} />
          <Bar dataKey="range" name="Observed p10–p90 (s)" maxBarSize={16} fill="var(--color-observed)" fillOpacity={0.3} isAnimationActive={false} />
          <Line dataKey="median" name="Observed median (s)" stroke="var(--color-observed)" dot={{ r: 3 }} connectNulls={false} isAnimationActive={false} />
        </ComposedChart>
      </Plot>
    })}
  </section>
}

function IntervalRow({ name, value, range, estimate, interval }: { name: string; value: string; range: string; estimate: number; interval: SpeedInterval }) {
  return <tr>
    <th scope="row" className="py-0.5 pr-3 text-left font-normal">{name}</th>
    <td className="pr-3 text-right">{value}</td>
    <td className="pr-3 text-right text-muted-foreground">{range}</td>
    <td>{precision(interval, estimate)}</td>
  </tr>
}

function ConfidenceSummary({ endpoint: e, points }: { endpoint: SpeedEndpoint; points: SpeedPoint[] }) {
  const { bands, rates, theta, spread } = e
  const coverage = spreadCoverage(points, e)
  const responses = Math.round(e.effective_samples)
  return <section aria-label="Confidence" className="space-y-2 rounded-md border p-3">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <h3 className="text-sm font-semibold">Confidence</h3>
      <Confidence endpoint={e} />
    </div>
    {e.status === "measured" || e.status === "stale"
      ? <p className="text-xs text-muted-foreground">Fitted to about {responses.toLocaleString()} {responses === 1 ? "response" : "responses"}. Older responses count for less.</p>
      : <p className="text-xs text-muted-foreground">No response from this endpoint has timed a rate yet.</p>}
    {bands && rates && theta && e.ttft_s !== null && <>
      <table aria-label="Confidence intervals" className="w-full text-xs tabular-nums">
        <thead className="text-muted-foreground"><tr>
          <th scope="col" className="text-left font-normal">Estimate</th><th scope="col" className="pr-3 text-right font-normal">Value</th>
          <th scope="col" className="pr-3 text-right font-normal">{BAND}</th><th scope="col" className="text-left font-normal">Precision</th>
        </tr></thead>
        <tbody>
          <IntervalRow name="Prefill (tok/s)" value={rate(rates.prefill_tps)} range={rateRange(bands.prefill_tps)} estimate={rates.prefill_tps} interval={bands.prefill_tps} />
          {bands.decode_tps && rates.decode_tps !== null && <IntervalRow name="Decode (tok/s)" value={rate(rates.decode_tps)} range={rateRange(bands.decode_tps)} estimate={rates.decode_tps} interval={bands.decode_tps} />}
          <IntervalRow name="Overhead" value={duration(theta.overhead)} range={durationRange(bands.overhead_s)} estimate={theta.overhead} interval={bands.overhead_s} />
          <IntervalRow name={e.kind === "decision" ? "Latency" : "First token"} value={duration(e.ttft_s)} range={durationRange(bands.ttft_s)} estimate={e.ttft_s} interval={bands.ttft_s} />
        </tbody>
      </table>
      <p className="text-xs text-muted-foreground">The true rate is likely inside each interval. A wide interval means the responses so far cannot pin that rate down, for example prefill when most of each prompt was cached.</p>
    </>}
    {spread && <p className="text-xs">
      For the fitted responses, the middle 80% of actual times differed from their estimates by {spreadText(spread)}.
      {e.reasoning_spread && points.some((p) => (p.reasoning ?? 0) > 0) && ` For responses that reasoned before answering, by ${spreadText(e.reasoning_spread)}.`}
      {coverage.total > 0 && ` Of the responses shown with earlier estimates, ${coverage.inside.toLocaleString()} of ${coverage.total.toLocaleString()} fell in that range.`}
    </p>}
  </section>
}

export function SpeedDetail({ endpoint, node, label, close, missing, reset }: { endpoint: SpeedEndpoint; node: NodeId; label: string; close: () => void; missing: () => void; reset: ReactNode }) {
  const client = useApp((s) => s.speedClient)
  const [detail, setDetail] = useState<SpeedDetailReport | null>(null)
  const [error, setError] = useState<string | null>(null)
  const onMissing = useEffectEvent(missing)
  useEffect(() => {
    const request = new AbortController()
    void client.detail(node, endpoint.id, request.signal).then((report) => {
      if (!request.signal.aborted) setDetail(report)
    }, (cause) => {
      if (request.signal.aborted) return
      if (cause instanceof Refused && cause.status === 404) onMissing()
      else setError(errorMessage(cause))
    })
    return () => request.abort()
  }, [client, node, endpoint.id])
  const e = detail?.endpoint ?? endpoint
  return <Sheet open onOpenChange={(open) => { if (!open) close() }}>
    <SheetContent className="sm:max-w-xl">
      <SheetHeader>
        <SheetTitle className="break-all">{e.provider}/{e.model}{e.fast && " (fast)"}</SheetTitle>
        <SheetDescription className="break-words">{label}{e.origin && ` · ${e.origin}`} · Typical prompt: {e.reference_context.toLocaleString()} tokens</SheetDescription>
      </SheetHeader>
      <SheetBody className="flex min-h-0 flex-1 flex-col gap-6 overflow-y-auto">
        {error ? <Notice tone="danger">Could not load measurements: {error}</Notice> : detail ? <>
          <ConfidenceSummary endpoint={detail.endpoint} points={detail.points} />
          <Charts {...detail} />
        </> : <p role="status">Loading measurements…</p>}
      </SheetBody>
      {reset && <SheetFooter>{reset}</SheetFooter>}
    </SheetContent>
  </Sheet>
}

function Charts({ endpoint: e, points }: SpeedDetailReport) {
  const [table, setTable] = useState(false)
  const decision = e.kind === "decision"
  const decode = points.flatMap((p) => p.decode_tps === null || p.decode_tps <= 0 ? [] : [{ x: p.decode_context, y: p.decode_tps, group: deliverySpan(p), span: p.visible_span_s ?? null }])
  const latency = decision ? points.map((p) => ({ x: p.uncached, y: p.total_s })) : []
  const total = points.flatMap((p) => p.predicted_total_s === null ? [] : [{ x: p.predicted_total_s, y: p.total_s }])
  const maxTime = Math.max(0, ...total.flatMap((p) => [p.x, p.y]))
  const spread = e.spread
  const equal = total.length ? [0, maxTime].map((x) => ({ x, y: x, band: spread && [x * spread.p10, x * spread.p90] as [number, number] })) : []
  const cached = median(points.map((p) => p.cached)) ?? 0
  const hidden = e.reference_reasoning
  const trend = dailyMedians(points, decision).filter((d) => d.ttft !== null || d.decode !== null)
  const time = decision ? LATENCY : FIRST
  const hasDecode = !decision && (e.decodes || decode.length > 0)
  return <>
    <Button size="sm" variant="outline" className="self-start" onClick={() => setTable(!table)}>{table ? "View charts" : "View as tables"}</Button>
    {hasDecode && <ScatterPlot title="Decode speed by context" x="Context (tokens)" y={DECODE} decode={decode} table={table}
      note={`Tokens per second (log scale) by context length. Diamonds: visible delivery spans <${SHORT_SPAN_S} s. Circles: sustained spans ≥${SHORT_SPAN_S} s. Crosses: span unavailable. Spans under 1 ms are shown but are too short for the decode fit. The line and shading show the model estimate and its 80% confidence interval.`}
      line={curve(Math.max(e.reference_context, ...decode.map((p) => p.x)), (x) => decodeTps(e.theta, x), (x) => decodeBand(e.theta, e.covariance, x))} />}
    {!decision && <ObservedFirstToken points={points} table={table} />}
    {(decision || e.theta) && <ScatterPlot title={decision ? "Latency vs prompt tokens" : "First token: conditional model reference"} x="Uncached input (tokens)" y={time} points={latency} table={table}
      lineName="Conditional model reference" bandName="Model 80% confidence interval"
      note={`${decision ? "Decision replies arrive whole; dots measure total latency, not time to first token. " : ""}The model line holds cached input at ${cached.toLocaleString()} tokens and hidden reasoning at ${hidden.toLocaleString()} tokens. Shading is the model’s 80% confidence interval, not the observed p10–p90 range.`}
      line={curve(Math.max(e.reference_context, ...points.map((p) => p.uncached)), (x) => ttft(e.theta, x, cached, hidden), (x) => ttftBand(e.theta, e.covariance, x, cached, hidden))} />}
    <Plot title="Daily medians" note={hasDecode ? "Decode speed (tok/s, left) and time to first token (seconds, right), by local day." : `${decision ? "Latency" : "Time to first token"} in seconds, by local day.`} table={table}
      columns={hasDecode ? ["Day", DECODE, FIRST] : ["Day", time]} rows={trend.map((d) => hasDecode ? [date(d.day), d.decode, d.ttft] : [date(d.day), d.ttft])}>
      <LineChart data={trend}>
        <CartesianGrid vertical={false} />
        <XAxis type="number" domain={["dataMin", "dataMax"]} dataKey="day" ticks={trend.map((d) => d.day)} tickFormatter={date} minTickGap={24} />
        <YAxis yAxisId="decode" hide={!hasDecode} width={36} tickFormatter={compact} /><YAxis yAxisId="ttft" orientation="right" width={36} tickFormatter={compact} />
        <ChartTooltip labelFormatter={(day) => date(Number(day))} content={<ChartTooltipContent />} />
        {hasDecode && <Line yAxisId="decode" name={DECODE} dataKey="decode" stroke="var(--color-observed)" isAnimationActive={false} />}
        <Line yAxisId="ttft" name={time} dataKey="ttft" stroke="var(--color-estimate)" isAnimationActive={false} />
      </LineChart>
    </Plot>
    <ScatterPlot title="Predicted vs. actual time" x="Predicted (s)" y="Actual (s)" points={total} table={table}
      note="Each estimate uses an earlier fit with the token counts known at completion; it is not a forecast made when the request was sent. The line marks equal times. Shading shows the middle 80% spread of past fitted responses."
      lineName="Equal times" bandName="Fitted p10–p90 spread" line={equal} />
  </>
}
