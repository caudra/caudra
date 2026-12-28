import { CircleCheckIcon, CircleGaugeIcon, CircleOffIcon, CircleSlashIcon, KeyRoundIcon, MonitorIcon, NetworkIcon, PinIcon, RefreshCwIcon, ServerIcon, type LucideIcon } from "lucide-react"
import { cn } from "cn"

import type { ProviderAccount, ProviderAccountPool } from "@/provider-accounts/api"
import type { NodeProviderAccounts } from "@/provider-accounts/fleet"
import { providerAccountName, providerAccountStates, LEND_ONLY, LEND_ONLY_DETAIL, listedAge, loginEndDate, NO_PROVIDER_ACCOUNTS, NODE_NO_PROVIDER_ACCOUNTS, readingAge, sessionUsage, type Thresholds } from "@/provider-accounts/usage"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { QuotaWindowRow } from "#web/provider-accounts/quota-bar"
import { AttentionMark } from "#web/attention/context"
import { FOCUSED_RING, useQuotaFocusAccount, useQuotaFocusPool } from "#web/attention/quota-focus"
import { DetailList, DetailRow, DetailSection } from "#web/components/surfaces/details"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill, type PillTone } from "#web/components/surfaces/status-pill"
import { Sticky, StickyStack } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { useFleetProviderAccounts } from "@/headless/use-provider-accounts"
import { useApp } from "@/store"

export const PROVIDER_ACCOUNTS_DETAIL = "Provider quotas on this server and on each node it manages, machine by machine."
export const UNPRICED_TURNS = "Some turns have no reported price."
export const OPEN_NODES = "Open Nodes"
const STATE_PILLS: Record<ProviderAccount["state"], { tone: PillTone; icon: LucideIcon }> = {
  healthy: { tone: "ok", icon: CircleCheckIcon },
  low: { tone: "warn", icon: CircleGaugeIcon },
  spent: { tone: "error", icon: CircleSlashIcon },
  signed_out: { tone: "muted", icon: CircleOffIcon },
  hub_unreachable: { tone: "warn", icon: CircleOffIcon },
}

function ProviderAccountCard({ node, provider, providerAccount, thresholds }: { node: NodeId; provider: string; providerAccount: ProviderAccount; thresholds: Thresholds }) {
  const { tone, icon } = STATE_PILLS[providerAccount.state]
  const name = providerAccountName(providerAccount)
  const focus = useQuotaFocusAccount(provider, name)
  return (
    <ListCard
      icon={KeyRoundIcon}
      title={name}
      pills={
        <>
          <StatusPill size="sm" tone={tone} icon={icon} label={providerAccountStates[providerAccount.state]} />
          <AttentionMark path={`account:${node}:${provider}:${name}`} />
          {providerAccount.pinned && <StatusPill size="sm" icon={PinIcon} label="Pinned" />}
          {providerAccount.lend_only && <StatusPill size="sm" label={LEND_ONLY} title={LEND_ONLY_DETAIL} />}
        </>
      }
      meta={[providerAccount.plan, loginEndDate(providerAccount), readingAge(providerAccount.reading_age_secs)].filter(Boolean).join(" · ")}
      className={cn(focus.focused && FOCUSED_RING)}
      {...focus.attributes}
    >
      {focus.note && <div className="mt-2">{focus.note}</div>}
      {providerAccount.windows.map((window) => (
        <div key={window.label} className="mt-2">
          <QuotaWindowRow providerAccount={name} label={window.label} used={window.used_percent} resetsAt={window.resets_at} thresholds={thresholds} limiting={focus.window === window.label} />
        </div>
      ))}
    </ListCard>
  )
}

function ProviderAccountsGroup({ node, provider }: { node: NodeId; provider: ProviderAccountPool }) {
  const focus = useQuotaFocusPool(provider.provider)
  return (
    <section aria-label={provider.name} className={cn("relative flex flex-col gap-2 rounded-lg", focus.focused && FOCUSED_RING)} {...focus.attributes}>
      <Sticky className={cn("-mb-1.25 pb-1", focus.focused ? "rounded-t-lg" : "-mx-4 -mt-1 px-4 pt-1")}>
        <h4 className="flex flex-wrap items-center gap-2 font-medium">
          {provider.name}
          {provider.auto && <StatusPill size="sm" label="Auto" />}
          <AttentionMark path={`pool:${node}:${provider.provider}`} />
        </h4>
      </Sticky>
      {focus.note}
      <ul className="flex flex-col gap-2">
        {provider.accounts.map((providerAccount) => (
          <ProviderAccountCard key={providerAccount.name} node={node} provider={provider.provider} providerAccount={providerAccount} thresholds={provider} />
        ))}
      </ul>
    </section>
  )
}

/** One machine's accounts, under its name once the server lists more than its own. `onOpen` shows the machine's own page. */
export function MachineProviderAccounts({ row, named, onOpen }: { row: NodeProviderAccounts; named: boolean; onOpen?: (node: NodeId) => void }) {
  const { providerAccounts, problem, readAt } = row
  const own = row.node === SELF_NODE
  const content = (
    <>
      {problem && <Notice tone={problem.failed ? "danger" : "info"} role={problem.failed ? "alert" : "status"}>{problem.text}</Notice>}
      {problem && providerAccounts && readAt !== null && <p className="text-xs text-muted-foreground">{listedAge(readAt)}</p>}
      {providerAccounts?.providers.length === 0 && <EmptyState icon={KeyRoundIcon}>{own ? NO_PROVIDER_ACCOUNTS : NODE_NO_PROVIDER_ACCOUNTS}</EmptyState>}
      {providerAccounts?.providers.map((provider) => <ProviderAccountsGroup key={provider.provider} node={row.node} provider={provider} />)}
    </>
  )
  if (!named) return content
  const Icon = own ? ServerIcon : MonitorIcon
  return (
    <section aria-label={row.label} data-testid="machine-provider-accounts" className="flex flex-col gap-3">
      <StickyStack
        className="-mx-4 -mt-0.5 -mb-1.25 px-4 pt-0.5 pb-1"
        header={
          <h3 className="flex items-center gap-2 text-sm font-semibold">
            <Icon aria-hidden className="size-4 text-muted-foreground" />
            {onOpen ? (
              <button type="button" className="min-w-0 text-left break-words underline-offset-2 hover:underline pointer-coarse:min-h-11" onClick={() => onOpen(row.node)} data-testid="open-machine-provider-accounts">{row.label}</button>
            ) : row.label}
            <AttentionMark path={`node:${row.node}`} compact />
          </h3>
        }
      >
        {content}
      </StickyStack>
    </section>
  )
}

/** A quick look at every machine's quotas. `openNode` shows one machine's accounts page, and `openNodes` the Nodes page. */
export default function ProviderAccountsPanel({ close, onCloseAutoFocus, openNode, openNodes }: { close: () => void; onCloseAutoFocus: (event: Event) => void; openNode?: (node: NodeId) => void; openNodes?: () => void }) {
  const { nodes, sources, busy, refresh } = useFleetProviderAccounts()
  const named = (sources?.length ?? 0) > 1
  const totals = useApp((state) => (state.activeSessionId ? state.sessions[state.activeSessionId]?.totals : undefined))
  const facts = sessionUsage(totals)
  return (
    <Dialog open onOpenChange={(open) => { if (!open) close() }}>
      <DialogContent className="sm:max-w-lg" onCloseAutoFocus={onCloseAutoFocus}>
        <DialogHeader>
          <div className="flex items-center gap-1 pr-8">
            <DialogTitle>Provider accounts</DialogTitle>
            <Button size="icon-sm" variant="ghost" className="ml-auto pointer-coarse:size-11" disabled={busy} aria-label="Refresh" title="Refresh" onClick={refresh}>
              <RefreshCwIcon className={cn(busy && "animate-spin motion-reduce:animate-none")} />
            </Button>
            {openNodes && (
              <Button size="icon-sm" variant="ghost" className="pointer-coarse:size-11" aria-label={OPEN_NODES} title={OPEN_NODES} onClick={openNodes} data-testid="provider-accounts-open-nodes">
                <NetworkIcon />
              </Button>
            )}
          </div>
          <DialogDescription>{PROVIDER_ACCOUNTS_DETAIL}</DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-5">
          {!nodes && <p role="status" className="text-muted-foreground">Loading accounts…</p>}
          {nodes?.map((row) => <MachineProviderAccounts key={row.node} row={row} named={named} onOpen={openNode} />)}
          {facts.length > 0 && (
            <DetailSection title="Session usage">
              <DetailList>
                {facts.map((fact) => (
                  <DetailRow key={fact.label} name={fact.label}>
                    <span className="tabular-nums">{fact.value}</span>
                  </DetailRow>
                ))}
              </DetailList>
              {totals && totals.priced < totals.reports && <p className="text-xs text-muted-foreground">{UNPRICED_TURNS}</p>}
            </DetailSection>
          )}
        </DialogBody>
      </DialogContent>
    </Dialog>
  )
}
