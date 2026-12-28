import { ChevronRightIcon, FingerprintIcon, InfoIcon, KeyRoundIcon, LockIcon, OctagonXIcon, PencilIcon, PlusIcon, ShieldCheckIcon, ShieldIcon, UnplugIcon, WebhookIcon } from "lucide-react"
import { useEffect, useState, type FormEvent, type ReactNode } from "react"
import { cn } from "cn"

import { ConfirmAction, DangerZone, type ConfirmActionProps } from "#web/components/surfaces/confirm-action"
import { CopyValue } from "#web/components/surfaces/copy-value"
import { DetailList, DetailRow, DetailSection } from "#web/components/surfaces/details"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard, RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { PanelHeader } from "#web/components/surfaces/panel-header"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "#web/components/ui/collapsible"
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogForm,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Sheet, SheetBody, SheetContent, SheetFooter } from "#web/components/ui/sheet"
import type { PanelSheet } from "#web/devices/devices-panel"
import { formatTime } from "@/devices/text"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { TOKEN_SPACE } from "#web/messaging/space-field"
import { LINK, useHeld, useNewHome, type NewHome } from "#web/spaces/page-scope"
import { LoadFailed } from "#web/spaces/parts"
import { usePageSpace } from "#web/spaces/space-pages"
import { GENERAL } from "@/spaces/api"
import { spaceOf } from "@/spaces/model"
import { moreElsewhere, placeInSpace, SPACE } from "@/spaces/text"
import { failureText, useApp, webhooksOn } from "@/store"
import type { CreatedMailToken, MailToken, NewMailToken, TokenPolicy } from "@/webhooks/api"
import { changeOf, formOf, limitsText, parseForm, type TokenForm } from "#web/webhooks/model"

export const WEBHOOKS_DETAIL = "Tokens that let programs, such as a CI service, post messages here."
export const NO_WEBHOOKS = "No webhook tokens yet. Create one to let a program post messages here."
export const MESSAGING_UNAVAILABLE = "Webhooks are unavailable on this hub."
export const SHOWN_ONCE = "Copy them now. The hub does not show them again, and this page discards them when you close the dialog."
export const BEARER_USAGE = "Send the secret in an Authorization: Bearer header."
export const SIGNED_USAGE = "Send the HMAC-SHA256 of each request body under the signing key in an X-Caudra-Signature: sha256=<hex> header."
export const REVOKE_DETAIL = "The hub refuses its requests from then on. Messages it already sent stay queued."
export const SIGNED_HINT = "Signed tokens need a hub on Linux or macOS. You cannot change this later."
export const SIGNED = "Signed"
export const REVOKED = "Revoked"
export const NEVER_USED = "Never used"
export const POLICIES: Record<TokenPolicy, { badge: string; choice: string }> = {
  hold: { badge: "Held for review", choice: "Hold every message for review" },
  accept: { badge: "Each agent decides", choice: "Let each agent's own setting for new messages decide" },
}
const SCOPES_HINT = "Separate with spaces or commas."
const SELECT = "h-9 w-full min-w-0 rounded-md border bg-background px-2 pointer-coarse:min-h-11"

function listText(items: string[]): string {
  return items.length > 0 ? items.join(", ") : "None"
}

function lastUsed(token: MailToken): string {
  return token.last_used_ms === null ? NEVER_USED : `Last used ${formatTime(token.last_used_ms)}`
}

function Secret({ name, value, testId, children }: { name: string; value: string; testId: string; children?: ReactNode }) {
  return (
    <div className="flex flex-col gap-1">
      <span className="text-xs font-medium">{name}</span>
      <CopyValue icon={KeyRoundIcon} value={value} what={name} label={`Copy ${name.toLowerCase()}`} testId={testId} copyTestId={`copy-${testId}`} />
      {children && <p className="text-xs text-muted-foreground">{children}</p>}
    </div>
  )
}

function Created({ created }: { created: CreatedMailToken }) {
  return (
    <>
      <DialogHeader>
        <DialogTitle>Token created</DialogTitle>
        <DialogDescription>{BEARER_USAGE}</DialogDescription>
      </DialogHeader>
      <DialogBody className="flex flex-col gap-3">
        <Notice tone="warning" role="status">{SHOWN_ONCE}</Notice>
        <Secret name="Secret" value={created.secret} testId="webhook-secret" />
        {created.signing_key !== undefined && (
          <Secret name="Signing key" value={created.signing_key} testId="webhook-signing-key">
            {SIGNED_USAGE}
          </Secret>
        )}
      </DialogBody>
      <DialogFooter showCloseButton />
    </>
  )
}

function Field({ label, note, problem, children }: { label: string; note?: string; problem?: string; children: ReactNode }) {
  return (
    <div className="grid gap-1 text-sm">
      <label className="grid gap-1">
        {label}
        {children}
      </label>
      {(problem ?? note) && (
        <p role={problem ? "alert" : undefined} className={cn("text-xs", problem ? "text-destructive" : "text-muted-foreground")}>
          {problem ?? note}
        </p>
      )}
    </div>
  )
}

/** The token's settings as a form, which `submit` saves once they parse. */
function TokenEditor({
  title,
  initial,
  creating,
  home,
  action,
  busy,
  submit,
}: {
  title: string
  initial: TokenForm
  creating: boolean
  home?: NewHome
  action: string
  busy: boolean
  submit: (token: NewMailToken) => Promise<void>
}) {
  const refresh = useApp((state) => state.refresh)
  const [form, setForm] = useState(initial)
  const [tried, setTried] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const parsed = parseForm(form)
  const problems = tried && !parsed.ok ? parsed.problems : {}
  const edit = (change: Partial<TokenForm>) => setForm((form) => ({ ...form, ...change }))
  const save = async (event: FormEvent) => {
    event.preventDefault()
    setTried(true)
    if (!parsed.ok || busy) return
    setError(null)
    try {
      await submit(parsed.token)
    } catch (error) {
      setError(failureText(error, refresh))
    }
  }
  return (
    <>
      <DialogHeader>
        <DialogTitle>{title}</DialogTitle>
        <DialogDescription>Choose the names and topics the token may reach, and its limits.</DialogDescription>
      </DialogHeader>
      <DialogForm onSubmit={(event) => void save(event)} noValidate data-testid="webhook-form">
        <DialogBody>
          <fieldset disabled={busy} className="flex flex-col gap-3">
            <Field label="Label" note="Recipients see this as the sender name." problem={problems.label}>
              <Input value={form.label} onChange={(event) => edit({ label: event.target.value })} aria-invalid={problems.label !== undefined} />
            </Field>
            {home?.field}
            <Field label="Messaging names" note={SCOPES_HINT}>
              <Input value={form.aliases} placeholder="@ci-watcher" onChange={(event) => edit({ aliases: event.target.value })} aria-invalid={problems.scopes !== undefined} />
            </Field>
            <Field label="Topic patterns" note={SCOPES_HINT} problem={problems.scopes}>
              <Input value={form.topics} placeholder="ci.**" onChange={(event) => edit({ topics: event.target.value })} aria-invalid={problems.scopes !== undefined} />
            </Field>
            <Field label="Policy">
              <select className={SELECT} value={form.policy} onChange={(event) => edit({ policy: event.target.value as TokenPolicy })}>
                {Object.entries(POLICIES).map(([policy, { choice }]) => (
                  <option key={policy} value={policy}>
                    {choice}
                  </option>
                ))}
              </select>
            </Field>
            <div className="grid gap-3 sm:grid-cols-3">
              <Field label="Requests a minute" problem={problems.ratePerMinute}>
                <Input inputMode="numeric" value={form.ratePerMinute} onChange={(event) => edit({ ratePerMinute: event.target.value })} aria-invalid={problems.ratePerMinute !== undefined} />
              </Field>
              <Field label="Messages a day" problem={problems.dailyMessages}>
                <Input inputMode="numeric" value={form.dailyMessages} onChange={(event) => edit({ dailyMessages: event.target.value })} aria-invalid={problems.dailyMessages !== undefined} />
              </Field>
              <Field label="Text a day, MiB" problem={problems.dailyMib}>
                <Input inputMode="decimal" value={form.dailyMib} onChange={(event) => edit({ dailyMib: event.target.value })} aria-invalid={problems.dailyMib !== undefined} />
              </Field>
            </div>
            {creating && (
              <div className="grid gap-1 text-sm">
                <label className="flex min-h-11 items-center gap-2">
                  <input type="checkbox" checked={form.signed} onChange={(event) => edit({ signed: event.target.checked })} />
                  Require a signature on each request
                </label>
                <p className="text-xs text-muted-foreground">{SIGNED_HINT}</p>
              </div>
            )}
          </fieldset>
          {error && (
            <p role="alert" className="mt-3 text-sm text-destructive" data-testid="webhook-form-error">
              {error}
            </p>
          )}
        </DialogBody>
        <DialogFooter>
          <Button type="submit" disabled={busy || home?.gone} data-testid="save-webhook">
            {action}
          </Button>
        </DialogFooter>
      </DialogForm>
    </>
  )
}

function NewToken({ busy, submit }: { busy: boolean; submit: (token: NewMailToken) => Promise<void> }) {
  const home = useNewHome({ hint: TOKEN_SPACE })
  const create = (token: NewMailToken) => submit({ ...token, scopes: { ...token.scopes, space: home.space } })
  return <TokenEditor title={home.title("New token")} initial={formOf()} creating home={home} action="Create" busy={busy} submit={create} />
}

/** Creates a token, then shows its secret until the dialog closes. Nothing
 * else holds the secret, and the dialog stays open while the hub answers so
 * the answer has somewhere to show. */
export function CreateWebhook() {
  const create = useApp((state) => state.createWebhook)
  const space = usePageSpace()
  const [open, setOpen] = useState(false)
  const [busy, setBusy] = useState(false)
  const [created, setCreated] = useState<CreatedMailToken | null>(null)
  const openChange = (next: boolean) => {
    if (busy) return
    setOpen(next)
    if (!next) setCreated(null)
  }
  const submit = async (token: NewMailToken) => {
    setBusy(true)
    try {
      setCreated(await create(token))
    } finally {
      setBusy(false)
    }
  }
  return (
    <Dialog open={open} onOpenChange={openChange}>
      <DialogTrigger asChild>
        <Button data-testid="new-webhook">
          <PlusIcon />
          New token
        </Button>
      </DialogTrigger>
      <DialogContent className="sm:max-w-md" showCloseButton={!busy} onInteractOutside={(event) => created !== null && event.preventDefault()}>
        {created ? <Created created={created} /> : <NewToken key={space?.id} busy={busy} submit={submit} />}
      </DialogContent>
    </Dialog>
  )
}

function EditWebhook({ token, open, onOpenChange }: { token: MailToken; open: boolean; onOpenChange: (open: boolean) => void }) {
  const change = useApp((state) => state.changeWebhook)
  const [busy, setBusy] = useState(false)
  const submit = async (wanted: NewMailToken) => {
    const changed = changeOf(token, wanted)
    setBusy(true)
    try {
      if (Object.keys(changed).length > 0) await change(token.id, changed)
      onOpenChange(false)
    } finally {
      setBusy(false)
    }
  }
  return (
    <Dialog open={open} onOpenChange={(next) => !busy && onOpenChange(next)}>
      <DialogContent className="sm:max-w-md" showCloseButton={!busy}>
        <TokenEditor title={`Edit ${token.label}`} initial={formOf(token)} creating={false} action="Save" busy={busy} submit={submit} />
      </DialogContent>
    </Dialog>
  )
}

function RevokeWebhook({ token, ...props }: { token: MailToken } & Pick<ConfirmActionProps, "open" | "onOpenChange" | "children">) {
  const revoke = useApp((state) => state.revokeWebhook)
  return <ConfirmAction title={`Revoke ${token.label}?`} detail={REVOKE_DETAIL} confirm="Revoke" onConfirm={() => void revoke(token.id)} testId="confirm-revoke-webhook" {...props} />
}

function Standing({ token }: { token: MailToken }) {
  if (token.revoked_ms !== null) return <StatusPill size="sm" tone="error" icon={OctagonXIcon} label={REVOKED} title={`${REVOKED} ${formatTime(token.revoked_ms)}`} />
  return <StatusPill size="sm" icon={token.policy === "hold" ? ShieldIcon : ShieldCheckIcon} label={POLICIES[token.policy].badge} data-testid="webhook-policy" />
}

function TokenCard({ token, onDetails }: { token: MailToken; onDetails: () => void }) {
  const [editing, setEditing] = useState(false)
  const [revoking, setRevoking] = useState(false)
  const used = useApp((state) => placeInSpace(state.spaces, token.scopes.space, lastUsed(token)))
  const live = token.revoked_ms === null
  const actions: RowAction[] = [
    ...(live ? [{ label: "Edit", icon: PencilIcon, onSelect: () => setEditing(true), movesFocus: true, testId: "edit-webhook" }] : []),
    { label: "Details…", icon: InfoIcon, onSelect: onDetails, movesFocus: true },
    ...(live ? [{ label: "Revoke…", icon: UnplugIcon, onSelect: () => setRevoking(true), destructive: true, movesFocus: true, testId: "revoke-webhook" }] : []),
  ]
  return (
    <ListCard
      icon={WebhookIcon}
      title={<span data-testid="webhook-label">{token.label}</span>}
      onOpen={onDetails}
      className={cn(!live && "opacity-70")}
      data-testid="webhook-card"
      data-token-id={token.id}
      pills={<Standing token={token} />}
      meta={
        <>
          {token.signed && (
            <span role="img" className="inline-flex" aria-label={SIGNED} title={SIGNED} data-testid="webhook-signed">
              <LockIcon aria-hidden className="size-3" />
            </span>
          )}
          <span className="min-w-0 flex-1" data-testid="webhook-used">{used}</span>
        </>
      }
      menu={<RowMenu label={`Actions for ${token.label}`} actions={actions} />}
    >
      {live && (
        <>
          <EditWebhook token={token} open={editing} onOpenChange={setEditing} />
          <RevokeWebhook token={token} open={revoking} onOpenChange={setRevoking} />
        </>
      )}
    </ListCard>
  )
}

/** What a token may reach, its limits and its history, with its revocation. */
function TokenDetails({ token, onOpenChange }: { token: MailToken | undefined; onOpenChange: (open: boolean) => void }) {
  const returnFocus = useFocusReturn(token !== undefined)
  const space = useApp(({ spaces }) => spaces && token?.scopes.space && spaceOf(spaces, token.scopes.space)?.path)
  return (
    <Dialog open={token !== undefined} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md" onCloseAutoFocus={returnFocus} data-testid="webhook-details">
        {token && (
          <>
            <DialogHeader>
              <div className="flex flex-wrap items-center gap-2">
                <DialogTitle>{token.label}</DialogTitle>
                <Standing token={token} />
              </div>
              <DialogDescription>{lastUsed(token)}</DialogDescription>
            </DialogHeader>
            <DialogBody className="flex flex-col gap-5">
              <CopyValue icon={FingerprintIcon} value={token.id} what="Token ID" label="Copy the token ID" testId="webhook-id" />
              <DetailSection title="Reach">
                <DetailList testId="webhook-scopes">
                  {space && <DetailRow name={SPACE}>{space}</DetailRow>}
                  <DetailRow name="Names">{listText(token.scopes.aliases)}</DetailRow>
                  <DetailRow name="Topics">{listText(token.scopes.topics)}</DetailRow>
                  <DetailRow name="Policy">{POLICIES[token.policy].choice}</DetailRow>
                  <DetailRow name="Limits">{limitsText(token)}</DetailRow>
                  <DetailRow name="Signature">{token.signed ? "Required" : "Not required"}</DetailRow>
                </DetailList>
              </DetailSection>
              <DetailSection title="History">
                <DetailList>
                  <DetailRow name="Created">{formatTime(token.created_ms)}</DetailRow>
                  <DetailRow name="Last used">{token.last_used_ms === null ? "Never" : formatTime(token.last_used_ms)}</DetailRow>
                  {token.revoked_ms !== null && <DetailRow name={REVOKED}>{formatTime(token.revoked_ms)}</DetailRow>}
                </DetailList>
              </DetailSection>
            </DialogBody>
            {token.revoked_ms === null && (
              <DangerZone>
                <RevokeWebhook token={token}>
                  <Button size="sm" variant="outline" className="text-destructive hover:text-destructive" data-testid="webhook-details-revoke">
                    <UnplugIcon />
                    Revoke
                  </Button>
                </RevokeWebhook>
              </DangerZone>
            )}
          </>
        )}
      </DialogContent>
    </Dialog>
  )
}

function TokenCards({ tokens, onDetails }: { tokens: MailToken[]; onDetails: (id: string) => void }) {
  return (
    <ul className="flex flex-col gap-2">
      {tokens.map((token) => (
        <TokenCard key={token.id} token={token} onDetails={() => onDetails(token.id)} />
      ))}
    </ul>
  )
}

export function WebhookList() {
  const listing = useApp((state) => state.webhookListing)
  const error = useApp((state) => state.webhooksError)
  const relist = useApp((state) => state.refreshWebhooks)
  const [shown, setShown] = useState<string | null>(null)
  const { space } = useHeld()
  const all = listing?.kind === "listed" ? listing.tokens : []
  const [everywhere, setEverywhere] = useState(false)
  const isHere = ({ scopes }: MailToken) => space === null || (scopes.space ?? GENERAL) === space.id
  const tokens = all.filter((token) => everywhere || isHere(token))
  const elsewhere = all.filter((token) => token.revoked_ms === null && !isHere(token)).length
  const live = tokens.filter((token) => token.revoked_ms === null)
  const revoked = tokens.filter((token) => token.revoked_ms !== null)
  return (
    <SheetBody className="flex flex-col gap-3">
      {error && (listing === null
        ? <LoadFailed retry={() => void relist()} data-testid="webhooks-error">{error}</LoadFailed>
        : <Notice tone="danger" role="alert" data-testid="webhooks-error">{error}</Notice>)}
      {listing?.kind === "unavailable" && <EmptyState icon={WebhookIcon}>{MESSAGING_UNAVAILABLE}</EmptyState>}
      {listing?.kind === "listed" && live.length === 0 && <EmptyState icon={WebhookIcon}>{NO_WEBHOOKS}</EmptyState>}
      {live.length > 0 && <TokenCards tokens={live} onDetails={setShown} />}
      {revoked.length > 0 && (
        <Collapsible className="flex flex-col gap-2">
          <CollapsibleTrigger asChild>
            <Button variant="ghost" size="sm" className="group self-start px-1 text-xs font-medium tracking-wide text-muted-foreground uppercase pointer-coarse:min-h-11" data-testid="revoked-webhooks">
              <ChevronRightIcon className="transition-transform duration-200 group-data-[state=open]:rotate-90 motion-reduce:transition-none" />
              {REVOKED} ({revoked.length})
            </Button>
          </CollapsibleTrigger>
          <CollapsibleContent>
            <TokenCards tokens={revoked} onDetails={setShown} />
          </CollapsibleContent>
        </Collapsible>
      )}
      {space && elsewhere > 0 && <button type="button" className={cn(LINK, "self-start text-sm pointer-coarse:min-h-11")} onClick={() => setEverywhere(!everywhere)} data-testid="webhooks-elsewhere">{everywhere ? `Only those of ${space.name}` : moreElsewhere(elsewhere)}</button>}
      <TokenDetails token={tokens.find((token) => token.id === shown)} onOpenChange={(open) => { if (!open) setShown(null) }} />
    </SheetBody>
  )
}

/** The hub's webhook tokens, read fresh each time it opens. */
export function WebhooksPanel({ open, onOpenChange, onCloseAutoFocus }: PanelSheet) {
  const refresh = useApp((state) => state.refreshWebhooks)
  const on = useApp(webhooksOn)
  useEffect(() => {
    if (open) void refresh()
  }, [open, refresh])
  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetContent className="sm:max-w-lg" onCloseAutoFocus={onCloseAutoFocus}>
        <PanelHeader title="Webhooks" topic="webhooks" description={WEBHOOKS_DETAIL} />
        <WebhookList key={usePageSpace()?.id} />
        {on && (
          <SheetFooter>
            <CreateWebhook />
          </SheetFooter>
        )}
      </SheetContent>
    </Sheet>
  )
}
