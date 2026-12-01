import { useEffect, type ReactNode } from "react"
import { KeyRoundIcon, LoaderCircleIcon, MonitorIcon, RefreshCwIcon, ServerIcon, type LucideIcon } from "lucide-react"
import { cn } from "cn"

import { QuotaWindowRow } from "#web/accounts/quota-bar"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { PageHeader } from "#web/fleet/layout"
import { HubLoginDialog } from "#web/hub-accounts/login-dialog"
import { AddProviderDialog } from "#web/hub-accounts/provider-dialog"
import type { Thresholds } from "@/accounts/usage"
import { useFleetHubAccounts } from "@/headless/use-hub-accounts"
import type { FleetHubAccount, HubReading, QuotaReading } from "@/hub-accounts/api"
import { COPILOT_REVOKE_NOTE, HUB_ACCOUNTS, HUB_READER, HUB_READING_STATES, isCopilot, KIND_LABELS, NEVER_LENT, NO_READING, providerName, READING_NOW, readingAgeOf, resetsAt, sendsTo, STALE, STALE_DETAIL, unlendableDetail } from "@/hub-accounts/text"
import { listedNodes, useApp } from "@/store"

export const HUB_ACCOUNTS_DETAIL =
  "Provider accounts this server stores. Choose which ones a node may borrow on that node's Accounts page. This server and each node read the quota on their own, and the readings are never added up."
export const NO_HUB_ACCOUNTS = "This server has no provider accounts yet. Sign in to one to lend it to your nodes."
export const LOADING_HUB_ACCOUNTS = "Loading accounts…"
export const LENT_TO_NONE = "Not lent to any node"
const REFRESH = "Refresh"

/** A node's label, or the start of its id once it is no longer paired. Lists the nodes as the page opens. */
function useNodeLabel() {
  const listed = useApp(listedNodes)
  const refresh = useApp((state) => state.refreshNodes)
  useEffect(() => {
    void refresh()
  }, [refresh])
  return (node: string) => listed.find((shown) => shown.id === node)?.label ?? node.slice(0, 8)
}

/** Who read a quota, and when, over what they read. */
function Reading({ icon: Icon, reader, age, stale, children, ...props }: { icon: LucideIcon; reader: string; age?: string; stale?: boolean; children: ReactNode; "data-testid": string }) {
  return (
    <div className="flex flex-col gap-1.5" {...props}>
      <div className="flex flex-wrap items-center gap-x-1.5 gap-y-1 text-xs">
        <Icon aria-hidden className="size-3.5 text-muted-foreground" />
        <span className="font-medium">{reader}</span>
        {age && <span className="text-muted-foreground">· {age}</span>}
        {stale && <StatusPill size="sm" tone="warn" label={STALE} title={STALE_DETAIL} />}
      </div>
      {children}
    </div>
  )
}

function Windows({ account, windows, thresholds }: { account: string; windows: QuotaReading["windows"]; thresholds: Thresholds }) {
  return windows.map((window) => <QuotaWindowRow key={window.label} account={account} label={window.label} used={window.used_percent} resetsAt={resetsAt(window)} thresholds={thresholds} />)
}

/** One node's latest reading of an account's quota, under the node's `label`. */
export function ReadingLines({ reading, label, account, thresholds }: { reading: QuotaReading; label: string; account: string; thresholds: Thresholds }) {
  return (
    <Reading icon={MonitorIcon} reader={label} age={readingAgeOf(reading)} data-testid="hub-account-reading">
      <Windows account={account} windows={reading.windows} thresholds={thresholds} />
    </Reading>
  )
}

/** What this server read itself of a subscription it stores. */
function HubOwnReading({ reading, account, thresholds }: { reading: HubReading; account: string; thresholds: Thresholds }) {
  const read = reading.state === "read" ? reading : null
  return (
    <Reading icon={ServerIcon} reader={HUB_READER} age={read ? readingAgeOf(read) : undefined} stale={read?.stale} data-testid="hub-own-reading">
      {reading.reading && (
        <p role="status" className="flex items-center gap-1.5 text-xs text-muted-foreground">
          <LoaderCircleIcon aria-hidden className="size-3.5 animate-spin motion-reduce:animate-none" />
          {READING_NOW}
        </p>
      )}
      {read && <Windows account={account} windows={read.windows} thresholds={thresholds} />}
      {reading.state === "failed" && <p className="text-xs text-destructive">{reading.reason}</p>}
      {!reading.reading && (reading.state === "not_read" || reading.state === "unsupported") && <p className="text-xs text-muted-foreground">{HUB_READING_STATES[reading.state]}</p>}
    </Reading>
  )
}

function FleetAccountCard({ account, label }: { account: FleetHubAccount; label: (node: string) => string }) {
  const lent = !account.leasable ? unlendableDetail(account.unlendable) : account.nodes.length === 0 ? LENT_TO_NONE : `Lent to ${account.nodes.map(label).join(", ")}`
  const pills = (
    <>
      <StatusPill size="sm" label={KIND_LABELS[account.kind]} />
      {!account.leasable && <StatusPill size="sm" label={NEVER_LENT} />}
    </>
  )
  const nodeReadings = account.readings.length > 0 || account.nodes.length > 0
  const meta = (
    <>
      <span>{lent}</span>
      {account.base_url && <span className="break-all" data-testid="hub-account-base-url">· {sendsTo(account.base_url)}</span>}
      {account.leasable && isCopilot(account.provider) && <span className="basis-full" data-testid="hub-account-revoke-note">{COPILOT_REVOKE_NOTE}</span>}
    </>
  )
  return (
    <ListCard icon={KeyRoundIcon} title={account.account} pills={pills} meta={meta} data-testid="hub-account">
      {(account.hub_reading || nodeReadings) && (
        <div className="mt-3 flex flex-col gap-3">
          {account.hub_reading && <HubOwnReading reading={account.hub_reading} account={account.account} thresholds={account} />}
          {account.readings.map((reading) => <ReadingLines key={reading.node} reading={reading} label={label(reading.node)} account={account.account} thresholds={account} />)}
          {nodeReadings && account.readings.length === 0 && <p className="text-xs text-muted-foreground">{NO_READING}</p>}
        </div>
      )}
    </ListCard>
  )
}

/** The hub's vault: every account it stores, which nodes borrow each, and what the hub and each node read of its quota. */
export function HubAccountsPage() {
  const { accounts, failure, refreshFailure, refresh, reload, busy } = useFleetHubAccounts()
  const label = useNodeLabel()
  const providers = [...new Set(accounts?.map((account) => account.provider))]
  return (
    <>
      <PageHeader
        title={HUB_ACCOUNTS}
        topic="hub-accounts"
        description={HUB_ACCOUNTS_DETAIL}
        actions={
          <>
            <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={busy} onClick={() => void refresh()} title={REFRESH} data-testid="hub-accounts-refresh">
              <RefreshCwIcon className={cn(busy && "animate-spin motion-reduce:animate-none")} />
              <span className="max-sm:sr-only">{REFRESH}</span>
            </Button>
            <AddProviderDialog onAdded={reload} />
            <HubLoginDialog onSigned={reload} />
          </>
        }
      />
      {refreshFailure && <Notice tone="danger" role="alert" data-testid="hub-accounts-refresh-failed">{refreshFailure}</Notice>}
      {failure && <Notice tone="danger" role="alert" data-testid="hub-accounts-failed">{failure}</Notice>}
      {accounts === null && !failure && <p role="status" className="text-muted-foreground">{LOADING_HUB_ACCOUNTS}</p>}
      {accounts?.length === 0 && <EmptyState icon={KeyRoundIcon}>{NO_HUB_ACCOUNTS}</EmptyState>}
      {providers.map((provider) => (
        <section key={provider} aria-label={providerName(provider)} className="flex flex-col gap-2">
          <h2 className="font-medium">{providerName(provider)}</h2>
          <ul className="flex flex-col gap-2">
            {accounts?.filter((account) => account.provider === provider).map((account) => <FleetAccountCard key={account.account} account={account} label={label} />)}
          </ul>
        </section>
      ))}
    </>
  )
}
