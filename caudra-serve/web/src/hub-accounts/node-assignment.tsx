import { useId } from "react"

import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import { Card, CardAction, CardContent, CardDescription, CardHeader, CardTitle } from "#web/components/ui/card"
import { Checkbox } from "#web/components/ui/checkbox"
import { Label } from "#web/components/ui/label"
import { HelpButton } from "#web/docs/help-button"
import { ReadingLines } from "#web/hub-accounts/accounts-page"
import { DISCARD, unsaved } from "#web/settings/settings-page"
import { useNodeHubAccounts, type LendingForm } from "@/headless/use-hub-accounts"
import type { ListedHubAccount } from "@/hub-accounts/api"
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
  const { accounts, managed, refused } = view.reply
  return (
    <section aria-label={HUB_ACCOUNTS_SECTION} className="flex flex-col gap-3" data-testid="node-hub-accounts">
      <Card size="sm">
        <CardHeader className="border-b">
          <CardTitle>{HUB_ACCOUNTS_SECTION}</CardTitle>
          <CardDescription>{ASSIGNMENT_DETAIL}</CardDescription>
          <CardAction>
            <HelpButton topic="hub-accounts" label={HUB_ACCOUNTS_SECTION} className="pointer-coarse:size-11" />
          </CardAction>
        </CardHeader>
        <CardContent className="flex flex-col gap-3 text-sm">
          {!managed && <p className="text-muted-foreground" data-testid="node-hub-accounts-unmanaged">{NOT_MANAGED_NOTICE}</p>}
          {accounts.length === 0 && <p className="text-muted-foreground">{NO_ACCOUNTS_TO_LEND}</p>}
          {accounts.length > 0 && (
            <ul className="flex flex-col divide-y">
              {accounts.map((account) => (
                <AssignmentRow key={`${account.kind}:${account.provider}/${account.account}`} account={account} chosen={form.chosen(account)} offered={managed && account.leasable} toggle={(on) => form.toggle(account, on)} />
              ))}
            </ul>
          )}
          {refused?.map((refusal) => <Notice key={refusal.slug} tone="warning" data-testid="node-hub-provider-refused">{refusedBecause(refusal.slug, refusal.code)}</Notice>)}
        </CardContent>
      </Card>
      <SaveBar form={form} lent="hub-accounts" />
    </section>
  )
}

/** One account the hub may lend: a box to lend it, then what the user should know about it, each line under its name. */
function AssignmentRow({ account, chosen, offered, toggle }: { account: ListedHubAccount; chosen: boolean; offered: boolean; toggle: (on: boolean) => void }) {
  const id = useId()
  const shared = sharedWith(account.shared_with)
  return (
    <li className="flex items-start gap-3 py-3 first:pt-0 last:pb-0">
      <Checkbox id={id} checked={chosen} disabled={!chosen && !offered} onCheckedChange={(checked) => toggle(checked === true)} className="mt-0.5 pointer-coarse:mt-0" data-account={`${account.provider}/${account.account}`} />
      <div className="flex min-w-0 flex-1 flex-col gap-1">
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
          <Label htmlFor={id} className="font-medium break-words">{providerName(account.provider)} · {account.account}</Label>
          <StatusPill size="sm" label={KIND_LABELS[account.kind]} />
          {!account.leasable && <StatusPill size="sm" tone="warn" label={NEVER_LENT} />}
        </div>
        {shared && <p className="text-xs text-muted-foreground">{shared}</p>}
        {account.base_url && <p className="text-xs break-all text-muted-foreground" data-testid="node-hub-account-base-url">{sendsTo(account.base_url)}</p>}
        {!account.leasable && <p className="text-xs text-muted-foreground">{unlendableDetail(account.unlendable)}</p>}
        {account.leasable && isCopilot(account.provider) && <p className="text-xs text-muted-foreground" data-testid="node-hub-account-revoke-note">{COPILOT_REVOKE_NOTE}</p>}
        {account.warning && <Notice tone="warning" data-testid="node-hub-accounts-warning"><span className="whitespace-pre-wrap">{account.warning}</span></Notice>}
        {account.usage && <ReadingLines reading={account.usage} label={THIS_NODE} account={account.account} thresholds={account} />}
      </div>
    </li>
  )
}

/** The changed selection and what the last save did, held at the bottom of the page while there are any, as the
 * settings page does. `lent` names what the hub lends in each test id, `hub-accounts` or `hub-models`. */
export function SaveBar({ form, lent }: { form: LendingForm; lent: string }) {
  if (form.changed === 0 && !form.failure && !form.notice) return null
  return (
    <div className="sticky bottom-0 z-10 -mx-1 flex flex-col gap-2 bg-background/95 px-1 pt-2 pb-[max(0.5rem,env(safe-area-inset-bottom))] backdrop-blur supports-backdrop-filter:bg-background/80" data-testid={`node-${lent}-save-bar`}>
      {form.failure && <Notice tone="danger" role="alert" data-testid={`node-${lent}-failure`} action={<Button size="sm" variant="outline" onClick={form.reload}>{RELOAD_ASSIGNMENT}</Button>}>{form.failure}</Notice>}
      {form.notice && <Notice tone="info" role="status" data-testid={`node-${lent}-saved`}>{form.notice}</Notice>}
      {form.changed > 0 && (
        <div className="flex items-center gap-2 rounded-xl border bg-card p-2 pl-3 shadow-sm">
          <span className="text-sm font-medium" role="status">{unsaved(form.changed)}</span>
          <Button size="sm" variant="ghost" disabled={form.saving} onClick={form.reload} className="ml-auto pointer-coarse:min-h-11">{DISCARD}</Button>
          <Button size="sm" disabled={form.saving} onClick={() => void form.save()} className="pointer-coarse:min-h-11" data-testid={`save-${lent}`}>
            {SAVE_ASSIGNMENT}
            <Badge variant="secondary">{form.changed}</Badge>
          </Button>
        </div>
      )}
    </div>
  )
}
