import type { FormEvent } from "react"

import { DetailSection } from "#web/components/surfaces/details"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { HelpButton } from "#web/docs/help-button"
import { ReadingLines } from "#web/hub-accounts/accounts-page"
import { useNodeHubAccounts } from "@/headless/use-hub-accounts"
import { COPILOT_REVOKE_NOTE, isCopilot, KIND_LABELS, NEVER_LENT, providerName, refusedBecause, sendsTo, sharedWith, unlendableDetail } from "@/hub-accounts/text"
import type { NodeId } from "@/lib/node"

export const HUB_ACCOUNTS_SECTION = "Hub accounts"
export const ASSIGNMENT_DETAIL = "Accounts this server lends the node. The node holds them in memory while it is linked, and only this server renews them."
export const NO_ACCOUNTS_TO_LEND = "This server has no accounts to lend. Sign in to one on its Accounts page."
export const LOADING_ASSIGNMENT = "Loading hub accounts…"
export const SAVE_ASSIGNMENT = "Save"
export const RELOAD_ASSIGNMENT = "Reload"
const THIS_NODE = "This node"
export const NOT_MANAGED_NOTICE = "This server does not manage the node, so it lends it no accounts. Run caudra link manage on the node to hand it to this one."
export const NOT_PAIRED_NOTICE = "Only a node paired with this server can borrow its accounts."

/** Which of the hub's accounts a paired node may borrow. */
export function NodeHubAccounts({ node }: { node: NodeId }) {
  const form = useNodeHubAccounts(node)
  const { view } = form
  if (view.state === "loading") return <p role="status" className="text-sm text-muted-foreground">{LOADING_ASSIGNMENT}</p>
  if (view.state === "unpaired") {
    return (
      <p className="flex items-center gap-1 text-sm text-muted-foreground" data-testid="node-hub-accounts-unpaired">
        {NOT_PAIRED_NOTICE}
        <HelpButton topic="pair-node" label={HUB_ACCOUNTS_SECTION} />
      </p>
    )
  }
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
  const { accounts, managed, warning, refused } = view.reply
  return (
    <DetailSection title={HUB_ACCOUNTS_SECTION} help={{ topic: "hub-accounts" }}>
      <form className="flex flex-col gap-3 text-sm" onSubmit={submit} data-testid="node-hub-accounts">
        <p className="text-muted-foreground">{ASSIGNMENT_DETAIL}</p>
        {!managed && <p className="text-muted-foreground" data-testid="node-hub-accounts-unmanaged">{NOT_MANAGED_NOTICE}</p>}
        {accounts.length === 0 && <p className="text-muted-foreground">{NO_ACCOUNTS_TO_LEND}</p>}
        <ul className="flex flex-col gap-1">
          {accounts.map((account) => {
            const shared = sharedWith(account.shared_with)
            const chosen = form.chosen(account)
            return (
              <li key={`${account.kind}:${account.provider}/${account.account}`} className="flex flex-col gap-1 py-1">
                <label className="flex min-h-11 flex-wrap items-center gap-2">
                  <input
                    type="checkbox"
                    checked={chosen}
                    disabled={!chosen && (!managed || !account.leasable)}
                    onChange={(event) => form.toggle(account, event.target.checked)}
                    data-account={`${account.provider}/${account.account}`}
                  />
                  <span className="font-medium">{providerName(account.provider)} · {account.account}</span>
                  <StatusPill size="sm" label={KIND_LABELS[account.kind]} />
                  {!account.leasable && <StatusPill size="sm" label={NEVER_LENT} />}
                  {shared && <span className="text-xs text-muted-foreground">{shared}</span>}
                </label>
                {account.base_url && <p className="pl-6 text-xs break-all text-muted-foreground" data-testid="node-hub-account-base-url">{sendsTo(account.base_url)}</p>}
                {!account.leasable && <p className="pl-6 text-xs text-muted-foreground">{unlendableDetail(account.unlendable)}</p>}
                {account.leasable && isCopilot(account.provider) && <p className="pl-6 text-xs text-muted-foreground" data-testid="node-hub-account-revoke-note">{COPILOT_REVOKE_NOTE}</p>}
                {account.usage && <div className="pl-6"><ReadingLines reading={account.usage} label={THIS_NODE} account={account.account} thresholds={account} /></div>}
              </li>
            )
          })}
        </ul>
        {refused?.map((refusal) => <Notice key={refusal.slug} tone="warning" data-testid="node-hub-provider-refused">{refusedBecause(refusal.slug, refusal.code)}</Notice>)}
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
