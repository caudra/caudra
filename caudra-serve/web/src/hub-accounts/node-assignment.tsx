import type { FormEvent } from "react"

import { DetailSection } from "#web/components/surfaces/details"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { ReadingLines } from "#web/hub-accounts/accounts-page"
import { useNodeHubAccounts } from "@/headless/use-hub-accounts"
import { KIND_LABELS, providerName, sharedWith } from "@/hub-accounts/text"
import type { NodeId } from "@/lib/node"

export const HUB_ACCOUNTS_SECTION = "Hub accounts"
export const ASSIGNMENT_DETAIL = "Accounts this server lends the node. The node holds them in memory while it is linked, and only this server renews them."
export const NO_ACCOUNTS_TO_LEND = "This server has no accounts to lend. Sign in to one on its Accounts page."
export const LOADING_ASSIGNMENT = "Loading hub accounts…"
export const SAVE_ASSIGNMENT = "Save"
export const RELOAD_ASSIGNMENT = "Reload"

/** Which of the hub's accounts a paired node may borrow. */
export function NodeHubAccounts({ node }: { node: NodeId }) {
  const form = useNodeHubAccounts(node)
  const { view } = form
  if (view.state === "loading") return <p role="status" className="text-sm text-muted-foreground">{LOADING_ASSIGNMENT}</p>
  if (view.state === "failed") {
    return (
      <Notice tone="danger" data-testid="node-hub-accounts-failed" action={<Button size="sm" variant="outline" onClick={form.reload}>{RELOAD_ASSIGNMENT}</Button>}>
        {view.message}
      </Notice>
    )
  }
  const submit = (event: FormEvent) => {
    event.preventDefault()
    void form.save()
  }
  const { accounts, warning } = view.reply
  return (
    <DetailSection title={HUB_ACCOUNTS_SECTION}>
      <form className="flex flex-col gap-3 text-sm" onSubmit={submit} data-testid="node-hub-accounts">
        <p className="text-muted-foreground">{ASSIGNMENT_DETAIL}</p>
        {accounts.length === 0 && <p className="text-muted-foreground">{NO_ACCOUNTS_TO_LEND}</p>}
        <ul className="flex flex-col gap-1">
          {accounts.map((account) => {
            const shared = sharedWith(account.shared_with)
            return (
              <li key={`${account.provider}/${account.account}`} className="flex flex-col gap-1 py-1">
                <label className="flex min-h-11 flex-wrap items-center gap-2">
                  <input
                    type="checkbox"
                    checked={form.chosen(account)}
                    onChange={(event) => form.toggle(account, event.target.checked)}
                    data-account={`${account.provider}/${account.account}`}
                  />
                  <span className="font-medium">{providerName(account.provider)} · {account.account}</span>
                  <StatusPill size="sm" label={KIND_LABELS[account.kind]} />
                  {shared && <span className="text-xs text-muted-foreground">{shared}</span>}
                </label>
                {account.usage && <div className="pl-6"><ReadingLines reading={account.usage} /></div>}
              </li>
            )
          })}
        </ul>
        {warning && <Notice tone="warning" data-testid="node-hub-accounts-warning"><span className="whitespace-pre-wrap">{warning}</span></Notice>}
        {form.failure && <Notice tone="danger" role="alert" data-testid="node-hub-accounts-failure">{form.failure}</Notice>}
        {form.notice && <p role="status" className="text-muted-foreground" data-testid="node-hub-accounts-saved">{form.notice}</p>}
        {accounts.length > 0 && (
          <div className="flex flex-wrap gap-2">
            <Button size="sm" type="submit" disabled={!form.edited || form.saving} data-testid="save-hub-accounts">{SAVE_ASSIGNMENT}</Button>
            {(form.edited || form.failure) && <Button size="sm" type="button" variant="ghost" onClick={form.reload}>{RELOAD_ASSIGNMENT}</Button>}
          </div>
        )}
      </form>
    </DetailSection>
  )
}
