import { CircleCheckIcon, CircleGaugeIcon, CircleOffIcon, CircleSlashIcon, KeyRoundIcon, MonitorIcon, NetworkIcon, PinIcon, RefreshCwIcon, ServerIcon, type LucideIcon } from "lucide-react"
import { cn } from "cn"

import type { Account, ProviderAccounts } from "@/accounts/api"
import type { NodeAccounts } from "@/accounts/fleet"
import { accountName, accountStates, listedAge, NO_ACCOUNTS, NODE_NO_ACCOUNTS, readingAge, resetText, sessionUsage, windowUsage, type Thresholds } from "@/accounts/usage"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { QuotaBar } from "#web/accounts/quota-bar"
import { DetailList, DetailRow, DetailSection } from "#web/components/surfaces/details"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill, type PillTone } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { useFleetAccounts } from "@/headless/use-accounts"
import { useApp } from "@/store"

export const ACCOUNTS_DETAIL = "Provider quotas on this server and on each node it manages, machine by machine."
export const UNPRICED_TURNS = "Some turns have no reported price."
export const OPEN_NODES = "Open Nodes"
const STATE_PILLS: Record<Account["state"], { tone: PillTone; icon: LucideIcon }> = {
  healthy: { tone: "ok", icon: CircleCheckIcon },
  low: { tone: "warn", icon: CircleGaugeIcon },
  spent: { tone: "error", icon: CircleSlashIcon },
  signed_out: { tone: "muted", icon: CircleOffIcon },
  hub_unreachable: { tone: "warn", icon: CircleOffIcon },
}

function AccountCard({ account, thresholds }: { account: Account; thresholds: Thresholds }) {
  const { tone, icon } = STATE_PILLS[account.state]
  return (
    <ListCard
      icon={KeyRoundIcon}
      title={accountName(account)}
      pills={
        <>
          <StatusPill size="sm" tone={tone} icon={icon} label={accountStates[account.state]} />
          {account.pinned && <StatusPill size="sm" icon={PinIcon} label="Pinned" />}
        </>
      }
      meta={[account.plan, readingAge(account.reading_age_secs)].filter(Boolean).join(" · ")}
    >
      {account.windows.map((window) => (
        <div key={window.label} className="mt-2 flex flex-col gap-1">
          <div className="flex flex-wrap justify-between gap-x-2 text-xs">
            <span>{windowUsage(window.label, window.used_percent)}</span>
            <span className="text-muted-foreground">{resetText(window.resets_at)}</span>
          </div>
          <QuotaBar label={`${accountName(account)} ${window.label} used`} used={window.used_percent} thresholds={thresholds} />
        </div>
      ))}
    </ListCard>
  )
}

function ProvidersList({ providers }: { providers: ProviderAccounts[] }) {
  return providers.map((provider) => (
    <section key={provider.provider} aria-label={provider.name} className="flex flex-col gap-2">
      <h4 className="flex items-center gap-2 font-medium">
        {provider.name}
        {provider.auto && <StatusPill size="sm" label="Auto" />}
      </h4>
      <ul className="flex flex-col gap-2">
        {provider.accounts.map((account) => (
          <AccountCard key={account.name} account={account} thresholds={provider} />
        ))}
      </ul>
    </section>
  ))
}

/** One machine's accounts, under its name once the server lists more than its own. `onOpen` shows the machine's own page. */
export function MachineAccounts({ row, named, onOpen }: { row: NodeAccounts; named: boolean; onOpen?: (node: NodeId) => void }) {
  const { accounts, problem, readAt } = row
  const own = row.node === SELF_NODE
  const content = (
    <>
      {problem && <Notice tone={problem.failed ? "danger" : "info"} role={problem.failed ? "alert" : "status"}>{problem.text}</Notice>}
      {problem && accounts && readAt !== null && <p className="text-xs text-muted-foreground">{listedAge(readAt)}</p>}
      {accounts?.providers.length === 0 && <EmptyState icon={KeyRoundIcon}>{own ? NO_ACCOUNTS : NODE_NO_ACCOUNTS}</EmptyState>}
      {accounts && <ProvidersList providers={accounts.providers} />}
    </>
  )
  if (!named) return content
  const Icon = own ? ServerIcon : MonitorIcon
  return (
    <section aria-label={row.label} data-testid="machine-accounts" className="flex flex-col gap-3">
      <h3 className="flex items-center gap-2 text-sm font-semibold">
        <Icon aria-hidden className="size-4 text-muted-foreground" />
        {onOpen ? (
          <button type="button" className="min-w-0 text-left break-words underline-offset-2 hover:underline pointer-coarse:min-h-11" onClick={() => onOpen(row.node)} data-testid="open-machine-accounts">{row.label}</button>
        ) : row.label}
      </h3>
      {content}
    </section>
  )
}

/** A quick look at every machine's quotas. `openNode` shows one machine's accounts page, and `openNodes` the Nodes page. */
export default function AccountsPanel({ close, onCloseAutoFocus, openNode, openNodes }: { close: () => void; onCloseAutoFocus: (event: Event) => void; openNode?: (node: NodeId) => void; openNodes?: () => void }) {
  const { nodes, sources, busy, refresh } = useFleetAccounts()
  const named = (sources?.length ?? 0) > 1
  const totals = useApp((state) => (state.activeSessionId ? state.sessions[state.activeSessionId]?.totals : undefined))
  const facts = sessionUsage(totals)
  return (
    <Dialog open onOpenChange={(open) => { if (!open) close() }}>
      <DialogContent className="sm:max-w-lg" onCloseAutoFocus={onCloseAutoFocus}>
        <DialogHeader>
          <div className="flex items-center gap-1 pr-8">
            <DialogTitle>Accounts</DialogTitle>
            <Button size="icon-sm" variant="ghost" className="ml-auto pointer-coarse:size-11" disabled={busy} aria-label="Refresh" title="Refresh" onClick={refresh}>
              <RefreshCwIcon className={cn(busy && "animate-spin motion-reduce:animate-none")} />
            </Button>
            {openNodes && (
              <Button size="icon-sm" variant="ghost" className="pointer-coarse:size-11" aria-label={OPEN_NODES} title={OPEN_NODES} onClick={openNodes} data-testid="accounts-open-nodes">
                <NetworkIcon />
              </Button>
            )}
          </div>
          <DialogDescription>{ACCOUNTS_DETAIL}</DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-5">
          {!nodes && <p role="status" className="text-muted-foreground">Loading accounts…</p>}
          {nodes?.map((row) => <MachineAccounts key={row.node} row={row} named={named} onOpen={openNode} />)}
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
