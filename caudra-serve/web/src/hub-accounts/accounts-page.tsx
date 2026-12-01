import { useEffect } from "react"
import { KeyRoundIcon, RefreshCwIcon } from "lucide-react"

import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { PageHeader } from "#web/fleet/layout"
import { HubLoginDialog } from "#web/hub-accounts/login-dialog"
import { useFleetHubAccounts } from "@/headless/use-hub-accounts"
import type { FleetHubAccount, QuotaReading } from "@/hub-accounts/api"
import { HUB_ACCOUNTS, KIND_LABELS, NEVER_LENT, NEVER_LENT_DETAIL, NO_READING, providerName, readingAgeOf, readingLines } from "@/hub-accounts/text"
import { listedNodes, useApp } from "@/store"

export const HUB_ACCOUNTS_DETAIL =
  "Provider accounts this server stores. Choose which ones a node may borrow on that node's Accounts page. Each node's quota reading shows on its own line, never added up."
export const NO_HUB_ACCOUNTS = "This server has no provider accounts yet. Sign in to one to lend it to your nodes."
export const LOADING_HUB_ACCOUNTS = "Loading accounts…"
export const LENT_TO_NONE = "Not lent to any node"

/** A node's label, or the start of its id once it is no longer paired. Lists the nodes as the page opens. */
function useNodeLabel() {
  const listed = useApp(listedNodes)
  const refresh = useApp((state) => state.refreshNodes)
  useEffect(() => {
    void refresh()
  }, [refresh])
  return (node: string) => listed.find((shown) => shown.id === node)?.label ?? node.slice(0, 8)
}

export function ReadingLines({ reading, label }: { reading: QuotaReading; label?: string }) {
  return (
    <div className="flex flex-col gap-0.5 text-xs" data-testid="hub-account-reading">
      <span className="text-muted-foreground">{[label, readingAgeOf(reading)].filter(Boolean).join(" · ")}</span>
      {readingLines(reading).map((line) => <span key={line}>{line}</span>)}
    </div>
  )
}

function FleetAccountCard({ account, label }: { account: FleetHubAccount; label: (node: string) => string }) {
  const lent = !account.leasable ? NEVER_LENT_DETAIL : account.nodes.length === 0 ? LENT_TO_NONE : `Lent to ${account.nodes.map(label).join(", ")}`
  const pills = (
    <>
      <StatusPill size="sm" label={KIND_LABELS[account.kind]} />
      {!account.leasable && <StatusPill size="sm" label={NEVER_LENT} />}
    </>
  )
  return (
    <ListCard icon={KeyRoundIcon} title={account.account} pills={pills} meta={lent} data-testid="hub-account">
      <div className="mt-2 flex flex-col gap-2">
        {account.readings.length === 0 ? <p className="text-xs text-muted-foreground">{NO_READING}</p> : account.readings.map((reading) => <ReadingLines key={reading.node} reading={reading} label={label(reading.node)} />)}
      </div>
    </ListCard>
  )
}

/** The hub's vault: every account it stores, which nodes borrow each, and what each node read of its quota. */
export function HubAccountsPage() {
  const { accounts, failure, reload } = useFleetHubAccounts()
  const label = useNodeLabel()
  const providers = [...new Set(accounts?.map((account) => account.provider))]
  return (
    <>
      <PageHeader
        title={HUB_ACCOUNTS}
        description={HUB_ACCOUNTS_DETAIL}
        actions={
          <>
            <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={reload} aria-label="Refresh" title="Refresh">
              <RefreshCwIcon />
            </Button>
            <HubLoginDialog onSigned={reload} />
          </>
        }
      />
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
