import { useEffect, useEffectEvent, useState, type ReactElement, type ReactNode } from "react"
import { Area, CartesianGrid, ComposedChart, Line, LineChart, Scatter, XAxis, YAxis } from "recharts"

import { Button } from "#web/components/ui/button"
import { ChartContainer, ChartTooltip, ChartTooltipContent } from "#web/components/ui/chart"
import { Sheet, SheetBody, SheetContent, SheetDescription, SheetFooter, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { Notice } from "#web/components/surfaces/notice"
import { Refused } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import type { NodeId } from "@/lib/node"
import { Confidence, duration, durationRange, rate, rateRange, spreadText } from "#web/usage/speed-parts"
import type { SpeedDetailReport, SpeedEndpoint, SpeedInterval, SpeedPoint } from "@/speed/api"
import { dailyMedians, decodeBand, decodeTps, median, precision, spreadCoverage, ttft, ttftBand } from "@/speed/model"
import { useApp } from "@/store"

const CHART = { observed: { color: "var(--usage-1)" }, estimate: { color: "var(--usage-2)" } }
const BAND = "80% interval"
const DECODE = "Decode (tok/s)"
const FIRST = "First token (s)"
const LATENCY = "Latency (s)"
const CURVE_STEPS = 32
const compact = new Intl.NumberFormat(undefined, { notation: "compact" }).format
const display = new Intl.NumberFormat(undefined, { maximumSignificantDigits: 4 }).format
const date = (day: number) => new Date(day).toLocaleDateString()

interface XY { x: number; y: number }
interface Estimated extends XY { band: [number, number] | null }
function curve(max: number, predict: (x: number) => number | null, interval: (x: number) => SpeedInterval | null): Estimated[] {
  return Array.from({ length: CURVE_STEPS + 1 }, (_, i) => i * max / CURVE_STEPS).flatMap((x) => {
    const y = predict(x)
    const range = interval(x)
    return y === null ? [] : [{ x, y, band: range && [range.low, range.high] }]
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
  return <section aria-label={title} className="space-y-2">
    <h3 className="text-sm font-semibold">{title}</h3>
    <p className="text-xs text-muted-foreground">{note}</p>
    {!rows.length ? <p className="text-sm text-muted-foreground">No measurements yet.</p> : table ? (
      <div className="max-h-60 overflow-auto">
        <table aria-label={title} className="w-full text-left text-xs tabular-nums">
          <thead><tr>{columns.map((col) => <th scope="col" key={col}>{col}</th>)}</tr></thead>
          <tbody>{rows.map((row, i) => <tr key={i}>{row.map((v, j) => <td key={j}>{typeof v === "number" ? display(v) : v ?? "—"}</td>)}</tr>)}</tbody>
        </table>
      </div>
    ) : <ChartContainer aria-label={title} className="h-44 w-full" config={CHART}>{children}</ChartContainer>}
  </section>
}

function ScatterPlot({ title, x, y, points, line, note, lineName = "Estimate", bandName = BAND, table }: {
  title: string; x: string; y: string; points: XY[]; line: Estimated[]; note: string; lineName?: string; bandName?: string; table: boolean
}) {
  const banded = line.some((p) => p.band)
  return <Plot title={title} note={note} table={table} columns={banded ? [x, y, "Series", `${bandName} low`, `${bandName} high`] : [x, y, "Series"]}
    rows={[...points.map((p) => [p.x, p.y, "Measured"]), ...line.map((p) => [p.x, p.y, lineName, ...(banded ? p.band ?? [null, null] : [])])]}>
    <ComposedChart data={line} margin={{ top: 8, right: 12, bottom: 4, left: 0 }}>
      <CartesianGrid vertical={false} />
      <XAxis type="number" dataKey="x" name={x} tickFormatter={compact} />
      <YAxis type="number" name={y} tickFormatter={compact} width={44} />
      <ChartTooltip content={<ChartTooltipContent />} />
      {banded && <Area dataKey="band" name={bandName} stroke="none" fill="var(--color-estimate)" fillOpacity={0.2} isAnimationActive={false} />}
      <Line dataKey="y" name={lineName} stroke="var(--color-estimate)" strokeWidth={2} dot={false} isAnimationActive={false} />
      <Scatter data={points} dataKey="y" name="Measured" fill="var(--color-observed)" fillOpacity={0.65} isAnimationActive={false} />
    </ComposedChart>
  </Plot>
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
  const coverage = spread && spreadCoverage(points, spread)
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
          <IntervalRow name="First token" value={duration(e.ttft_s)} range={durationRange(bands.ttft_s)} estimate={e.ttft_s} interval={bands.ttft_s} />
        </tbody>
      </table>
      <p className="text-xs text-muted-foreground">The true rate is likely inside each interval. A wide interval means the responses so far cannot pin that rate down, for example prefill when most of each prompt was cached.</p>
    </>}
    {spread && <p className="text-xs">
      Single responses vary more: 80% should land within {spreadText(spread)} of the predicted time.
      {coverage && coverage.total > 0 && ` Of the responses shown, ${coverage.inside.toLocaleString()} of ${coverage.total.toLocaleString()} did.`}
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
  const decode = points.flatMap((p) => p.decode_tps === null ? [] : [{ x: p.decode_context, y: p.decode_tps }])
  const first = points.flatMap((p) => p.ttft_s === null ? [] : [{ x: p.uncached, y: p.ttft_s }])
  const total = points.flatMap((p) => p.predicted_total_s === null ? [] : [{ x: p.predicted_total_s, y: p.total_s }])
  const maxTime = Math.max(0, ...total.flatMap((p) => [p.x, p.y]))
  const spread = e.spread
  const equal = total.length ? [0, maxTime].map((x) => ({ x, y: x, band: spread && [x * spread.p10, x * spread.p90] as [number, number] })) : []
  const cached = median(points.map((p) => p.cached)) ?? 0
  const hidden = e.reference_reasoning
  const trend = dailyMedians(points).filter((d) => d.ttft !== null || d.decode !== null)
  const time = e.decodes ? FIRST : LATENCY
  return <>
    <Button size="sm" variant="outline" className="self-start" onClick={() => setTable(!table)}>{table ? "View charts" : "View as tables"}</Button>
    {e.decodes && <ScatterPlot title="Decode speed by context" x="Context (tokens)" y={DECODE} points={decode} table={table}
      note="Tokens per second by context length. The line shows the estimate, the shading its 80% confidence interval."
      line={curve(Math.max(e.reference_context, ...decode.map((p) => p.x)), (x) => decodeTps(e.theta, x), (x) => decodeBand(e.theta, e.covariance, x))} />}
    <ScatterPlot title={e.decodes ? "Time to first token" : "Latency vs prompt tokens"} x="Uncached input (tokens)" y={time} points={first} table={table}
      note={`Seconds by uncached input length. The line assumes ${cached.toLocaleString()} cached tokens${hidden ? ` and ${hidden.toLocaleString()} hidden reasoning tokens` : ""}, the shading is its 80% confidence interval.`}
      line={curve(Math.max(e.reference_context, ...first.map((p) => p.x)), (x) => ttft(e.theta, x, cached, hidden), (x) => ttftBand(e.theta, e.covariance, x, cached, hidden))} />
    <Plot title="Daily medians" note={e.decodes ? "Decode speed (tok/s, left) and time to first token (seconds, right), by local day." : "Latency in seconds, by local day."} table={table}
      columns={e.decodes ? ["Day", DECODE, FIRST] : ["Day", LATENCY]} rows={trend.map((d) => e.decodes ? [date(d.day), d.decode, d.ttft] : [date(d.day), d.ttft])}>
      <LineChart data={trend}>
        <CartesianGrid vertical={false} />
        <XAxis type="number" domain={["dataMin", "dataMax"]} dataKey="day" ticks={trend.map((d) => d.day)} tickFormatter={date} minTickGap={24} />
        <YAxis yAxisId="decode" hide={!e.decodes} width={36} tickFormatter={compact} /><YAxis yAxisId="ttft" orientation="right" width={36} tickFormatter={compact} />
        <ChartTooltip labelFormatter={(day) => date(Number(day))} content={<ChartTooltipContent />} />
        {e.decodes && <Line yAxisId="decode" name={DECODE} dataKey="decode" stroke="var(--color-observed)" isAnimationActive={false} />}
        <Line yAxisId="ttft" name={time} dataKey="ttft" stroke="var(--color-estimate)" isAnimationActive={false} />
      </LineChart>
    </Plot>
    <ScatterPlot title="Predicted vs. actual time" x="Predicted (s)" y="Actual (s)" points={total} table={table}
      note="Actual seconds by predicted seconds. On the line, the times match. The shading shows where 80% of responses should land."
      lineName="Equal times" bandName="80% of responses" line={equal} />
  </>
}
