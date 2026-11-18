import type { Account } from "@/accounts/api"
import { accountStates, NO_ACCOUNTS, readingAge, resetText, sessionUsage, windowUsage } from "@/accounts/usage"
import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { useAccounts } from "@/headless/use-accounts"
import { useApp } from "@/store"

function AccountRow({ account }: { account: Account }) {
  return <li className="space-y-2 rounded-md border p-3">
    <div className="flex flex-wrap items-center gap-2">
      <span className="font-medium break-all">{account.name}</span>
      <Badge variant="secondary">{accountStates[account.state]}</Badge>
      {account.pinned && <Badge variant="outline">Pinned</Badge>}
      {account.plan && <span className="text-muted-foreground">{account.plan}</span>}
    </div>
    {account.windows.map(window => <div key={window.label} className="space-y-1">
      <div className="flex flex-wrap justify-between gap-x-2 text-xs"><span>{windowUsage(window.label, window.used_percent)}</span><span className="text-muted-foreground">{resetText(window.resets_at)}</span></div>
      <progress aria-label={`${account.name} ${window.label} used`} className="block h-1.5 w-full overflow-hidden rounded-full accent-primary" value={window.used_percent} max={100} />
    </div>)}
    <p className="text-xs text-muted-foreground">{readingAge(account.reading_age_secs)}</p>
  </li>
}

export default function AccountsPanel({ close, onCloseAutoFocus }: { close: () => void; onCloseAutoFocus: (event: Event) => void }) {
  const { data, error, busy, refresh } = useAccounts()
  const totals = useApp(state => state.activeSessionId ? state.sessions[state.activeSessionId]?.totals : undefined)
  const facts = sessionUsage(totals)
  return <Dialog open onOpenChange={open => { if (!open) close() }}>
    <DialogContent className="sm:max-w-lg" onCloseAutoFocus={onCloseAutoFocus}>
      <DialogHeader>
        <DialogTitle>Accounts</DialogTitle>
        <DialogDescription>Provider quotas on this server. Linked nodes are not included.</DialogDescription>
      </DialogHeader>
      <DialogBody className="space-y-4">
        <Button size="sm" variant="outline" disabled={busy} onClick={refresh}>Refresh</Button>
        {error && <p role="alert" className="text-destructive">{error}</p>}
        {!data && !error && <p role="status">Loading accounts…</p>}
        {data?.providers.length === 0 && <p>{NO_ACCOUNTS}</p>}
        {data?.providers.map(provider => <section key={provider.provider} className="space-y-2">
          <h3 className="flex items-center gap-2 font-semibold">{provider.name}{provider.auto && <Badge variant="outline">Auto</Badge>}</h3>
          <ul className="space-y-2">{provider.accounts.map(account => <AccountRow key={account.name} account={account} />)}</ul>
        </section>)}
        {facts.length > 0 && <section className="space-y-2">
          <h3 className="font-semibold">Session usage</h3>
          <dl>{facts.map(fact => <div key={fact.label} className="flex justify-between gap-2"><dt className="text-muted-foreground">{fact.label}</dt><dd className="tabular-nums">{fact.value}</dd></div>)}</dl>
          {totals && totals.priced < totals.reports && <p className="text-xs text-muted-foreground">Some turns have no reported price.</p>}
        </section>}
      </DialogBody>
    </DialogContent>
  </Dialog>
}
