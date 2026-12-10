import { useState } from "react"

import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { Notice } from "#web/components/surfaces/notice"
import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import { Card, CardAction, CardContent, CardHeader, CardTitle } from "#web/components/ui/card"
import { usePageVisible } from "#web/hooks/use-page-visible"
import { StackBody, StackHead, StackRow, StackTable, Td, Th } from "#web/usage/parts"
import { SpeedDetail } from "#web/usage/speed-detail"
import { useSpeed, type NodeSpeed } from "@/headless/use-speed"
import { errorMessage } from "@/lib/error-message"
import type { NodeId } from "@/lib/node"
import type { SpeedEndpoint } from "@/speed/api"
import { useApp } from "@/store"
import { coverageSummary } from "@/usage/text"
import { relativeTime } from "@/apps/text"

const STATUS = {
  measured: ["Measured", "Based on recent responses from this endpoint."],
  stale: ["Stale", "Few recent responses count toward this estimate."],
  prior: ["Prior", "A starting estimate, not yet measured on this endpoint."],
  unknown: ["Unknown", "Not enough data to estimate speed."],
} as const
const EMPTY = "Speeds appear after Caudra streams responses from a model."
const PREFILL = "Prefill (tok/s)"
const DECODE = "Decode (tok/s)"
const number = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 })
const rate = (n: number | null) => n === null ? "—" : number.format(n)
const duration = (s: number | null) => s === null ? "—" : s < 1 ? `${Math.round(s * 1000)} ms` : `${number.format(s)} s`

function EndpointRow({ endpoint: e, open }: { endpoint: SpeedEndpoint; open: () => void }) {
  const [status, hint] = STATUS[e.status]
  return (
    <StackRow className="cursor-pointer hover:bg-muted/50" onClick={open}>
      <Td lead label="Model" className="max-w-72 break-words">
        <button type="button" className="text-left font-medium hover:underline" onClick={(event) => { event.stopPropagation(); open() }}>{e.provider}/{e.model}</button>
        {e.local && <Badge variant="outline">Local</Badge>} {e.fast && <Badge variant="outline">Fast</Badge>}
        {e.kind === "decision" && <Badge variant="outline" title="Decision replies arrive whole, so Caudra times only their latency.">Decisions</Badge>}
        {e.origin && <div className="break-all text-xs text-muted-foreground">{e.origin}</div>}
      </Td>
      <Td label={PREFILL}>{rate(e.rates?.prefill_tps ?? null)}</Td>
      <Td label={DECODE}>{rate(e.rates?.decode_tps ?? null)}</Td>
      <Td label="Overhead">{duration(e.theta?.overhead ?? null)}</Td>
      <Td label="First token">{duration(e.ttft_s)}</Td>
      <Td label="Spread">{e.spread ? `${number.format(e.spread.p10)}×–${number.format(e.spread.p90)}×` : "—"}</Td>
      <Td label="Status">
        <Badge variant="secondary" title={`${hint} Confidence: ${Math.round(e.confidence * 100)}%.`}>{status}</Badge>
        {e.buffered && <Badge variant="outline" title="Sends the answer at once.">Buffered</Badge>}
      </Td>
      <Td label="Samples">{e.samples.toLocaleString()}</Td>
      <Td label="Last used" title={new Date(e.last_used_ms).toLocaleString()}>{relativeTime(e.last_used_ms)}</Td>
    </StackRow>
  )
}

function ResetSpeed({ node, endpoint, refresh }: { node: NodeSpeed; endpoint?: SpeedEndpoint; refresh: () => void }) {
  const client = useApp((s) => s.speedClient)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const target = endpoint ? `${endpoint.provider}/${endpoint.model}${endpoint.fast ? " (fast)" : ""}${endpoint.origin ? ` at ${endpoint.origin}` : ""} on ${node.label}` : `all endpoints on ${node.label}`
  async function reset() {
    setBusy(true)
    setError(null)
    try { await client.reset(node.node, endpoint?.id); refresh() }
    catch (cause) { setError(errorMessage(cause)) }
    finally { setBusy(false) }
  }
  return (
    <div>
      <ConfirmAction title="Reset speed estimates?" detail={`This deletes the measurements for ${target}. It cannot be undone.`} confirm="Reset" onConfirm={() => void reset()}>
        <Button size="sm" variant="outline" disabled={busy}>{endpoint ? "Reset endpoint" : "Reset all"}</Button>
      </ConfirmAction>
      {error && <Notice tone="danger">Could not reset: {error}</Notice>}
    </div>
  )
}

export function SpeedView({ only }: { only?: NodeId }) {
  const { nodes, total, error, refresh } = useSpeed(only, usePageVisible())
  const [removed, setRemoved] = useState(false)
  const [selected, select] = useState<{ node: NodeId; id: number } | null>(null)
  const node = nodes?.find((row) => row.node === selected?.node)
  const endpoint = node?.endpoints.find((e) => e.id === selected?.id)
  const included = nodes?.filter((row) => row.problem === null) ?? []
  return (
    <div className="flex min-w-0 flex-col gap-4">
      {error && <Notice tone="danger">{error}</Notice>}
      {removed && <Notice tone="info" role="status">This endpoint was reset or removed.</Notice>}
      {!nodes && !error && <p role="status">Loading speed estimates…</p>}
      {nodes && <div className="rounded-md border px-3 py-2 text-sm text-muted-foreground">
        {!total ? "Node unavailable." : coverageSummary(included.length, total)}
        {nodes.map((row) => row.problem && <p key={row.node}><strong>{row.label}:</strong> {row.problem}</p>)}
      </div>}
      {included.map((row) => (
        <Card key={row.node} size="sm">
          <CardHeader><CardTitle>{row.label}</CardTitle>{row.canReset && row.endpoints.length > 0 && <CardAction><ResetSpeed node={row} refresh={() => refresh(row.node)} /></CardAction>}</CardHeader>
          <CardContent className="overflow-x-auto">
            {!row.endpoints.length ? <p className="text-sm text-muted-foreground">{EMPTY}</p> : <StackTable aria-label={`Model speeds on ${row.label}`}>
              <caption className="pb-2 text-left text-xs text-muted-foreground">Rates and first-token times use a typical uncached prompt. Spread estimates the range of actual time divided by predicted time.</caption>
              <StackHead><Th numeric={false}>Model</Th>{[PREFILL, DECODE, "Overhead", "First token", "Spread", "Status", "Samples", "Last used"].map((label) => <Th key={label}>{label}</Th>)}</StackHead>
              <StackBody>{row.endpoints.map((e) => <EndpointRow key={e.id} endpoint={e} open={() => { setRemoved(false); select({ node: row.node, id: e.id }) }} />)}</StackBody>
            </StackTable>}
          </CardContent>
        </Card>
      ))}
      {node && endpoint && <SpeedDetail key={`${node.node}/${endpoint.id}`} endpoint={endpoint} node={node.node} label={node.label} close={() => select(null)}
        missing={() => { setRemoved(true); select(null); refresh(node.node) }}
        reset={node.canReset && <ResetSpeed node={node} endpoint={endpoint} refresh={() => { select(null); refresh(node.node) }} />} />}
    </div>
  )
}
