import { useEffect, useEffectEvent, useState, type ReactElement, type ReactNode } from "react"
import { CartesianGrid, Line, LineChart, Scatter, ScatterChart, XAxis, YAxis } from "recharts"

import { Button } from "#web/components/ui/button"
import { ChartContainer, ChartTooltip, ChartTooltipContent } from "#web/components/ui/chart"
import { Sheet, SheetBody, SheetContent, SheetDescription, SheetFooter, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { Notice } from "#web/components/surfaces/notice"
import { Refused } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import type { NodeId } from "@/lib/node"
import type { SpeedDetailReport, SpeedEndpoint } from "@/speed/api"
import { dailyMedians, decodeTps, median, ttft } from "@/speed/model"
import { useApp } from "@/store"

const CHART = { observed: { color: "var(--usage-1)" }, estimate: { color: "var(--usage-2)" } }
const DECODE = "Decode (tok/s)"
const FIRST = "First token (s)"
const LATENCY = "Latency (s)"
const CURVE_STEPS = 32
const compact = new Intl.NumberFormat(undefined, { notation: "compact" }).format
const display = new Intl.NumberFormat(undefined, { maximumSignificantDigits: 4 }).format
const date = (day: number) => new Date(day).toLocaleDateString()

interface XY { x: number; y: number }
function curve(max: number, predict: (x: number) => number | null): XY[] {
  return Array.from({ length: CURVE_STEPS + 1 }, (_, i) => i * max / CURVE_STEPS).flatMap((x) => {
    const y = predict(x)
    return y === null ? [] : [{ x, y }]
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

function ScatterPlot({ title, x, y, points, line, note, lineName = "Estimate", table }: {
  title: string; x: string; y: string; points: XY[]; line: XY[]; note: string; lineName?: string; table: boolean
}) {
  return <Plot title={title} note={note} table={table} columns={[x, y, "Series"]}
    rows={[...points.map((p) => [p.x, p.y, "Measured"]), ...line.map((p) => [p.x, p.y, lineName])]}>
    <ScatterChart margin={{ top: 8, right: 12, bottom: 4, left: 0 }}>
      <CartesianGrid vertical={false} />
      <XAxis type="number" dataKey="x" name={x} tickFormatter={compact} />
      <YAxis type="number" dataKey="y" name={y} tickFormatter={compact} width={44} />
      <ChartTooltip content={<ChartTooltipContent />} />
      <Scatter data={points} name="Measured" fill="var(--color-observed)" fillOpacity={0.65} isAnimationActive={false} />
      <Scatter data={line} name={lineName} line={{ stroke: "var(--color-estimate)", strokeWidth: 2 }} shape={() => <g />} isAnimationActive={false} />
    </ScatterChart>
  </Plot>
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
        {error ? <Notice tone="danger">Could not load measurements: {error}</Notice> : detail ? <Charts {...detail} /> : <p role="status">Loading measurements…</p>}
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
  const cached = median(points.map((p) => p.cached)) ?? 0
  const trend = dailyMedians(points).filter((d) => d.ttft !== null || d.decode !== null)
  const time = e.decodes ? FIRST : LATENCY
  return <>
    <Button size="sm" variant="outline" className="self-start" onClick={() => setTable(!table)}>{table ? "View charts" : "View as tables"}</Button>
    {e.decodes && <ScatterPlot title="Decode speed by context" x="Context (tokens)" y={DECODE} points={decode} table={table}
      note="Tokens per second by context length. The line shows the estimate." line={curve(Math.max(e.reference_context, ...decode.map((p) => p.x)), (x) => decodeTps(e.theta, x))} />}
    <ScatterPlot title={e.decodes ? "Time to first token" : "Latency vs prompt tokens"} x="Uncached input (tokens)" y={time} points={first} table={table}
      note={`Seconds by uncached input length. The line assumes ${cached.toLocaleString()} cached tokens.`} line={curve(Math.max(e.reference_context, ...first.map((p) => p.x)), (x) => ttft(e.theta, x, cached))} />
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
    <ScatterPlot title="Predicted vs. actual time" x="Predicted (s)" y="Actual (s)" points={total} table={table} note="Actual seconds by predicted seconds. On the line, the times match."
      lineName="Equal times" line={total.length ? [{ x: 0, y: 0 }, { x: maxTime, y: maxTime }] : []} />
  </>
}
