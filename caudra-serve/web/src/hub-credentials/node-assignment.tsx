import { useId } from "react"

import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import { Card, CardAction, CardContent, CardDescription, CardHeader, CardTitle } from "#web/components/ui/card"
import { Checkbox } from "#web/components/ui/checkbox"
import { Label } from "#web/components/ui/label"
import { HelpButton } from "#web/docs/help-button"
import { ReadingLines } from "#web/hub-credentials/credentials-page"
import { DISCARD, unsaved } from "#web/settings/save-words"
import { useNodeHubCredentials, type LendingForm } from "@/headless/use-hub-credentials"
import type { ListedHubCredential } from "@/hub-credentials/api"
import { COPILOT_REVOKE_NOTE, isCopilot, KIND_LABELS, NEVER_LENT, providerName, refusedBecause, sendsTo, sharedWith, unlendableDetail } from "@/hub-credentials/text"
import type { NodeId } from "@/lib/node"

export const HUB_CREDENTIALS_SECTION = "Hub credentials"
export const ASSIGNMENT_DETAIL = "Credentials this server lends the node. The node holds them in memory while it is linked, and only this server renews them."
export const NO_CREDENTIALS_TO_LEND = "This server has no credentials to lend. Add one on its Credentials page."
export const LOADING_ASSIGNMENT = "Loading hub credentials…"
export const SAVE_ASSIGNMENT = "Save"
export const RELOAD_ASSIGNMENT = "Reload"
const THIS_NODE = "This node"
export const NOT_MANAGED_NOTICE = "This server does not manage the node, so it lends it no credentials. Run caudra link manage on the node to hand it to this one."
export const NOT_PAIRED_NOTICE = "Only a node paired with this server can borrow its credentials."

/** Which of the hub's credentials a paired node may borrow. */
export function NodeHubCredentials({ node }: { node: NodeId }) {
  const form = useNodeHubCredentials(node)
  const { view } = form
  if (view.state === "loading") return <p role="status" className="text-sm text-muted-foreground">{LOADING_ASSIGNMENT}</p>
  if (view.state === "unpaired") {
    return (
      <p className="flex items-center gap-1 text-sm text-muted-foreground" data-testid="node-hub-credentials-unpaired">
        {NOT_PAIRED_NOTICE}
        <HelpButton topic="pair-node" label={HUB_CREDENTIALS_SECTION} />
      </p>
    )
  }
  if (view.state === "failed") {
    return (
      <Notice tone="danger" data-testid="node-hub-credentials-failed" action={<Button size="sm" variant="outline" onClick={form.reload}>{RELOAD_ASSIGNMENT}</Button>}>
        {view.message}
      </Notice>
    )
  }
  const { provider_accounts: credentials, managed, refused } = view.reply
  return (
    <section aria-label={HUB_CREDENTIALS_SECTION} className="flex flex-col gap-3" data-testid="node-hub-credentials">
      <Card size="sm">
        <CardHeader className="border-b">
          <CardTitle>{HUB_CREDENTIALS_SECTION}</CardTitle>
          <CardDescription>{ASSIGNMENT_DETAIL}</CardDescription>
          <CardAction>
            <HelpButton topic="hub-credentials" label={HUB_CREDENTIALS_SECTION} className="pointer-coarse:size-11" />
          </CardAction>
        </CardHeader>
        <CardContent className="flex flex-col gap-3 text-sm">
          {!managed && <p className="text-muted-foreground" data-testid="node-hub-credentials-unmanaged">{NOT_MANAGED_NOTICE}</p>}
          {credentials.length === 0 && <p className="text-muted-foreground">{NO_CREDENTIALS_TO_LEND}</p>}
          {credentials.length > 0 && (
            <ul className="flex flex-col divide-y">
              {credentials.map((credential) => (
                <AssignmentRow key={`${credential.kind}:${credential.provider}/${credential.provider_account}`} credential={credential} chosen={form.chosen(credential)} offered={managed && credential.leasable} toggle={(on) => form.toggle(credential, on)} />
              ))}
            </ul>
          )}
          {refused?.map((refusal) => <Notice key={refusal.slug} tone="warning" data-testid="node-hub-provider-refused">{refusedBecause(refusal.slug, refusal.code)}</Notice>)}
        </CardContent>
      </Card>
      <SaveBar form={form} lent="hub-credentials" />
    </section>
  )
}

/** One credential the hub may lend: a box to lend it, then what the user should know about it, each line under its name. */
function AssignmentRow({ credential, chosen, offered, toggle }: { credential: ListedHubCredential; chosen: boolean; offered: boolean; toggle: (on: boolean) => void }) {
  const id = useId()
  const shared = sharedWith(credential.shared_with)
  return (
    <li className="flex items-start gap-3 py-3 first:pt-0 last:pb-0">
      <Checkbox id={id} checked={chosen} disabled={!chosen && !offered} onCheckedChange={(checked) => toggle(checked === true)} className="mt-0.5 pointer-coarse:mt-0" data-credential={`${credential.provider}/${credential.provider_account}`} />
      <div className="flex min-w-0 flex-1 flex-col gap-1">
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
          <Label htmlFor={id} className="font-medium break-words">{providerName(credential.provider)} · {credential.provider_account}</Label>
          <StatusPill size="sm" label={KIND_LABELS[credential.kind]} />
          {!credential.leasable && <StatusPill size="sm" tone="warn" label={NEVER_LENT} />}
        </div>
        {shared && <p className="text-xs text-muted-foreground">{shared}</p>}
        {credential.base_url && <p className="text-xs break-all text-muted-foreground" data-testid="node-hub-credential-base-url">{sendsTo(credential.base_url)}</p>}
        {!credential.leasable && <p className="text-xs text-muted-foreground">{unlendableDetail(credential.unlendable)}</p>}
        {credential.leasable && isCopilot(credential.provider) && <p className="text-xs text-muted-foreground" data-testid="node-hub-credential-revoke-note">{COPILOT_REVOKE_NOTE}</p>}
        {credential.warning && <Notice tone="warning" data-testid="node-hub-credentials-warning"><span className="whitespace-pre-wrap">{credential.warning}</span></Notice>}
        {credential.usage && <ReadingLines reading={credential.usage} label={THIS_NODE} credential={credential.provider_account} thresholds={credential} />}
      </div>
    </li>
  )
}

/** The changed selection and what the last save did, held at the bottom of the page while there are any, as the
 * settings page does. `lent` names what the hub lends in each test id, `hub-credentials` or `hub-models`. */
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
