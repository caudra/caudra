import { CircleCheckIcon, CircleGaugeIcon, CircleOffIcon, CircleSlashIcon, KeyRoundIcon, PinIcon, RefreshCwIcon, type LucideIcon } from "lucide-react"
import { cn } from "cn"

import type { Account } from "@/accounts/api"
import { accountStates, NO_ACCOUNTS, readingAge, resetText, sessionUsage, windowUsage } from "@/accounts/usage"
import { DetailList, DetailRow, DetailSection } from "#web/components/surfaces/details"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill, type PillTone } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { useAccounts } from "@/headless/use-accounts"
import { useApp } from "@/store"

export const ACCOUNTS_DETAIL = "Provider quotas on this server. Linked nodes are not included."
export const UNPRICED_TURNS = "Some turns have no reported price."
const STATE_PILLS: Record<Account["state"], { tone: PillTone; icon: LucideIcon }> = {
  healthy: { tone: "ok", icon: CircleCheckIcon },
  low: { tone: "warn", icon: CircleGaugeIcon },
  spent: { tone: "error", icon: CircleSlashIcon },
  signed_out: { tone: "muted", icon: CircleOffIcon },
}

function AccountCard({ account }: { account: Account }) {
  const { tone, icon } = STATE_PILLS[account.state]
  return (
    <ListCard
      icon={KeyRoundIcon}
      title={account.name}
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
          <progress aria-label={`${account.name} ${window.label} used`} className="block h-1.5 w-full overflow-hidden rounded-full accent-primary" value={window.used_percent} max={100} />
        </div>
      ))}
    </ListCard>
  )
}

export default function AccountsPanel({ close, onCloseAutoFocus }: { close: () => void; onCloseAutoFocus: (event: Event) => void }) {
  const { data, error, busy, refresh } = useAccounts()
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
          </div>
          <DialogDescription>{ACCOUNTS_DETAIL}</DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-5">
          {error && <Notice tone="danger" role="alert">{error}</Notice>}
          {!data && !error && <p role="status" className="text-muted-foreground">Loading accounts…</p>}
          {data?.providers.length === 0 && <EmptyState icon={KeyRoundIcon}>{NO_ACCOUNTS}</EmptyState>}
          {data?.providers.map((provider) => (
            <section key={provider.provider} aria-label={provider.name} className="flex flex-col gap-2">
              <h3 className="flex items-center gap-2 font-medium">
                {provider.name}
                {provider.auto && <StatusPill size="sm" label="Auto" />}
              </h3>
              <ul className="flex flex-col gap-2">
                {provider.accounts.map((account) => (
                  <AccountCard key={account.name} account={account} />
                ))}
              </ul>
            </section>
          ))}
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
