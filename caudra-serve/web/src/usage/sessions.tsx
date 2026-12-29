import type { ReactNode } from "react"

import { Button } from "#web/components/ui/button"
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "#web/components/ui/card"
import { Sheet, SheetBody, SheetContent, SheetDescription, SheetFooter, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { Notice } from "#web/components/surfaces/notice"
import { Sticky } from "#web/components/surfaces/sticky"
import { useOpenSession } from "#web/router"
import { StackBody, StackHead, StackRow, StackTable, Td, Th } from "#web/usage/parts"
import { WarmingCard } from "#web/usage/warming"
import { formatTime } from "@/devices/text"
import { useUsageSession } from "@/headless/use-usage"
import type { NodeId } from "@/lib/node"
import { baseName } from "@/lib/paths"
import { useApp } from "@/store"
import type { SessionSlice } from "@/usage/api"
import { MS_PER_SECOND } from "@/usage/calendar"
import { sliceTokens, type FleetSession } from "@/usage/fleet"
import { cacheHitRate, formatCost, formatCount, formatShare } from "@/usage/format"
import {
  BILLED,
  BY_MODEL,
  BY_PURPOSE,
  CACHE_HIT,
  COVERED_SHORT,
  LAST_ACTIVE,
  LOADING_SESSION,
  MODEL,
  NAME,
  NO_PRICE,
  NO_SESSIONS,
  NODE,
  OPEN_SESSION,
  PROJECT,
  SESSION,
  SESSION_BILLED,
  SESSION_COVERED,
  SESSION_DETAIL,
  SESSION_TOKENS,
  SESSION_FILTERS,
  TOKENS,
  TOP_SESSIONS,
  TOP_SESSIONS_DETAIL,
  UNTITLED,
  WORKTREE,
} from "@/usage/text"

const shownCost = (cost: number | null) => (cost === null ? NO_PRICE : formatCost(cost))
const lastActive = (seconds: number) => formatTime(seconds * MS_PER_SECOND)

/** The costliest sessions active in the range. A row opens its sheet. */
export function TopSessions({ sessions, aggregate, narrowed, onOpen }: { sessions: readonly FleetSession[]; aggregate: boolean; narrowed: boolean; onOpen: (session: FleetSession) => void }) {
  return (
    <Card size="sm" data-testid="usage-sessions">
      <CardHeader>
        <CardTitle>{TOP_SESSIONS}</CardTitle>
        <CardDescription>{TOP_SESSIONS_DETAIL}{narrowed && ` ${SESSION_FILTERS}`}</CardDescription>
      </CardHeader>
      <CardContent>
        {sessions.length === 0 ? (
          <EmptyState compact>{NO_SESSIONS}</EmptyState>
        ) : (
          <StackTable>
            <StackHead>
              <Th numeric={false}>{SESSION}</Th>
              {aggregate && <Th numeric={false}>{NODE}</Th>}
              <Th numeric={false}>{MODEL}</Th>
              <Th>{SESSION_BILLED}</Th>
              <Th>{SESSION_COVERED}</Th>
              <Th>{SESSION_TOKENS}</Th>
              <Th>{LAST_ACTIVE}</Th>
            </StackHead>
            <StackBody>
              {sessions.map((session) => (
                <StackRow key={`${session.node} ${session.id}`} className="cursor-pointer hover:bg-muted/50" onClick={() => onOpen(session)} data-testid="usage-session-row">
                  <Td lead label={SESSION} className="max-w-72">
                    <button type="button" className="flex max-w-full min-w-0 flex-col text-left focus-visible:outline-2 focus-visible:outline-ring" onClick={(event) => { event.stopPropagation(); onOpen(session) }}>
                      <span className="truncate">{session.title || UNTITLED}</span>
                      {session.cwd && <span className="truncate text-xs text-muted-foreground" title={session.cwd}>{session.cwd}</span>}
                    </button>
                  </Td>
                  {aggregate && <Td label={NODE} className="text-left">{session.nodeLabel}</Td>}
                  <Td label={MODEL} className="max-w-48 truncate text-left">{session.model}</Td>
                  <Td label={SESSION_BILLED}>{shownCost(session.cost)}</Td>
                  <Td label={SESSION_COVERED}>{shownCost(session.subscription_cost)}</Td>
                  <Td label={SESSION_TOKENS}>{formatCount(sliceTokens(session))}</Td>
                  <Td label={LAST_ACTIVE}>{lastActive(session.updated_at)}</Td>
                </StackRow>
              ))}
            </StackBody>
          </StackTable>
        )}
      </CardContent>
    </Card>
  )
}

function SliceTable({ title, slices }: { title: string; slices: readonly SessionSlice[] }) {
  if (slices.length === 0) return null
  return (
    <section aria-label={title} className="flex flex-col gap-1">
      <Sticky className="-mx-4 -mt-1 -mb-1.25 px-4 py-1"><h3 className="text-sm font-medium">{title}</h3></Sticky>
      <StackTable>
        <StackHead>
          <Th numeric={false}>{NAME}</Th>
          <Th>{BILLED}</Th>
          <Th>{COVERED_SHORT}</Th>
          <Th>{TOKENS}</Th>
          <Th>{CACHE_HIT}</Th>
        </StackHead>
        <StackBody>
          {slices.map((slice) => (
            <StackRow key={slice.label}>
              <Td lead label={NAME} className="break-all">{slice.label}</Td>
              <Td label={BILLED}>{shownCost(slice.cost)}</Td>
              <Td label={COVERED_SHORT}>{shownCost(slice.subscription_cost)}</Td>
              <Td label={TOKENS}>{formatCount(sliceTokens(slice))}</Td>
              <Td label={CACHE_HIT}>{formatShare(cacheHitRate(slice))}</Td>
            </StackRow>
          ))}
        </StackBody>
      </StackTable>
    </section>
  )
}

function Fact({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex flex-col">
      <dt className="text-xs text-muted-foreground">{label}</dt>
      <dd className="break-all">{children}</dd>
    </div>
  )
}

/** The spend one session recorded, and a way to open it when the workspace lists it. */
export function SessionSheet({ node, id, nodeLabel, onClose }: { node: NodeId; id: string; nodeLabel: string | null; onClose: () => void }) {
  const view = useUsageSession(node, id)
  const listed = useApp((state) => state.known[id] !== undefined)
  const openSession = useOpenSession()
  const detail = view.state === "ready" ? view.detail : null
  return (
    <Sheet open onOpenChange={(open) => { if (!open) onClose() }}>
      <SheetContent className="sm:max-w-xl" data-testid="usage-session-sheet">
        <SheetHeader>
          <SheetTitle className="break-words">{detail ? detail.title || UNTITLED : SESSION}</SheetTitle>
          <SheetDescription>{SESSION_DETAIL}</SheetDescription>
        </SheetHeader>
        <SheetBody className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto">
          {view.state === "loading" && <p role="status" className="text-muted-foreground">{LOADING_SESSION}</p>}
          {view.state === "failed" && <Notice tone="warning" data-testid="usage-session-problem">{view.message}</Notice>}
          {detail && (
            <>
              <dl className="grid grid-cols-2 gap-3 text-sm">
                {detail.project && <Fact label={PROJECT}>{detail.project}</Fact>}
                {detail.worktree && detail.worktree !== detail.project && <Fact label={WORKTREE}><span title={detail.worktree}>{baseName(detail.worktree)}</span></Fact>}
                {nodeLabel !== null && <Fact label={NODE}>{nodeLabel}</Fact>}
                {detail.model && <Fact label={MODEL}>{detail.model}</Fact>}
                <Fact label={LAST_ACTIVE}>{lastActive(detail.updated_at)}</Fact>
                <Fact label={BILLED}>{shownCost(detail.totals.cost)}</Fact>
                <Fact label={COVERED_SHORT}>{shownCost(detail.totals.subscription_cost)}</Fact>
                <Fact label={TOKENS}>{formatCount(sliceTokens(detail.totals))}</Fact>
                <Fact label={CACHE_HIT}>{formatShare(cacheHitRate(detail.totals))}</Fact>
              </dl>
              <SliceTable title={BY_MODEL} slices={detail.by_model} />
              <SliceTable title={BY_PURPOSE} slices={detail.by_purpose} />
              <WarmingCard warming={detail.warming} />
            </>
          )}
        </SheetBody>
        {listed && (
          <SheetFooter>
            <Button onClick={() => openSession(id)} className="pointer-coarse:min-h-11" data-testid="usage-open-session">{OPEN_SESSION}</Button>
          </SheetFooter>
        )}
      </SheetContent>
    </Sheet>
  )
}
