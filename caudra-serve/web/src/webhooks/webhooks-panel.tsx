import { CheckIcon, PlusIcon } from "lucide-react"
import { useEffect, useState, type FormEvent, type ReactNode } from "react"
import { cn } from "cn"

import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from "#web/components/ui/alert-dialog"
import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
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
import {
  Sheet,
  SheetBody,
  SheetClose,
  SheetContent,
  SheetDescription,
  SheetFooter,
  SheetHeader,
  SheetTitle,
} from "#web/components/ui/sheet"
import type { PanelSheet } from "#web/devices/devices-panel"
import { formatTime } from "@/devices/text"
import { HelpButton } from "#web/docs/help-button"
import { useCopied } from "#web/hooks/use-copied"
import { failureText, useApp, webhooksOn } from "@/store"
import type { CreatedMailToken, MailToken, NewMailToken, TokenPolicy } from "@/webhooks/api"
import { changeOf, formOf, limitsText, parseForm, type TokenForm } from "#web/webhooks/model"

export const WEBHOOKS_DETAIL =
  "A webhook token lets a program, such as a CI service, post messages to this hub over HTTP. Each token reaches only the messaging names and topic patterns it lists."
export const NO_WEBHOOKS = "This hub has no webhook tokens. Create one to let a program post messages here."
export const MESSAGING_OFF = "This hub routes no messages, so it takes no webhooks. Turn on agent messaging to use them."
export const SHOWN_ONCE = "Copy them now. The hub does not show them again, and this page discards them when you close the dialog."
export const BEARER_USAGE = "Send the secret in an Authorization: Bearer header."
export const SIGNED_USAGE = "Send the HMAC-SHA256 of each request body under the signing key in an X-Caudra-Signature: sha256=<hex> header."
export const REVOKE_DETAIL = "The hub refuses its requests from then on. Messages it already sent stay queued."
export const SIGNED_HINT = "Signed tokens need a hub on Linux or macOS. You cannot change this later."
export const POLICIES: Record<TokenPolicy, { badge: string; choice: string }> = {
  hold: { badge: "Held for review", choice: "Hold every message for review" },
  accept: { badge: "Inbound policy decides", choice: "Let the recipient's inbound policy decide" },
}
const SCOPES_HINT = "Separate with spaces or commas."
const SELECT = "h-9 rounded-md border bg-background px-2 pointer-coarse:min-h-11"

function listText(items: string[]): string {
  return items.length > 0 ? items.join(", ") : "None"
}

function SecretField({ name, value, testId }: { name: string; value: string; testId: string }) {
  const copied = useCopied()
  return (
    <div className="flex flex-col gap-1">
      <span className="text-xs font-medium">{name}</span>
      <div className="flex items-center gap-2 rounded-md border bg-muted/30 p-2">
        <code className="min-w-0 flex-1 font-mono text-xs break-all" data-testid={testId}>
          {value}
        </code>
        <Button
          size="sm"
          variant="outline"
          aria-label={copied.said ?? `Copy ${name.toLowerCase()}`}
          onClick={() => void copied.copy(value, name)}
          data-testid={`copy-${testId}`}
        >
          {copied.said ? <><CheckIcon />Copied</> : "Copy"}
        </Button>
      </div>
    </div>
  )
}

function Created({ created }: { created: CreatedMailToken }) {
  return (
    <>
      <DialogHeader>
        <DialogTitle>Token created</DialogTitle>
        <DialogDescription>{SHOWN_ONCE}</DialogDescription>
      </DialogHeader>
      <DialogBody className="flex flex-col gap-3">
        <SecretField name="Secret" value={created.secret} testId="webhook-secret" />
        {created.signing_key !== undefined && <SecretField name="Signing key" value={created.signing_key} testId="webhook-signing-key" />}
        <p className="text-xs text-muted-foreground">{BEARER_USAGE}</p>
        {created.signing_key !== undefined && <p className="text-xs text-muted-foreground">{SIGNED_USAGE}</p>}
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
  action,
  busy,
  submit,
}: {
  title: string
  initial: TokenForm
  creating: boolean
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
          <Button type="submit" disabled={busy} data-testid="save-webhook">
            {action}
          </Button>
        </DialogFooter>
      </DialogForm>
    </>
  )
}

/** Creates a token, then shows its secret until the dialog closes. Nothing
 * else holds the secret, and the dialog stays open while the hub answers so
 * the answer has somewhere to show. */
export function CreateWebhook() {
  const create = useApp((state) => state.createWebhook)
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
        <Button size="sm" data-testid="new-webhook">
          <PlusIcon />
          New token
        </Button>
      </DialogTrigger>
      <DialogContent className="sm:max-w-md" showCloseButton={!busy} onInteractOutside={(event) => created !== null && event.preventDefault()}>
        {created ? <Created created={created} /> : <TokenEditor title="New token" initial={formOf()} creating action="Create" busy={busy} submit={submit} />}
      </DialogContent>
    </Dialog>
  )
}

function EditWebhook({ token }: { token: MailToken }) {
  const change = useApp((state) => state.changeWebhook)
  const [open, setOpen] = useState(false)
  const [busy, setBusy] = useState(false)
  const submit = async (wanted: NewMailToken) => {
    const changed = changeOf(token, wanted)
    setBusy(true)
    try {
      if (Object.keys(changed).length > 0) await change(token.id, changed)
      setOpen(false)
    } finally {
      setBusy(false)
    }
  }
  return (
    <Dialog open={open} onOpenChange={(next) => !busy && setOpen(next)}>
      <DialogTrigger asChild>
        <Button size="sm" variant="outline" data-testid="edit-webhook">
          Edit
        </Button>
      </DialogTrigger>
      <DialogContent className="sm:max-w-md" showCloseButton={!busy}>
        <TokenEditor title={`Edit ${token.label}`} initial={formOf(token)} creating={false} action="Save" busy={busy} submit={submit} />
      </DialogContent>
    </Dialog>
  )
}

function RevokeWebhook({ token }: { token: MailToken }) {
  const revoke = useApp((state) => state.revokeWebhook)
  return (
    <AlertDialog>
      <AlertDialogTrigger asChild>
        <Button size="sm" variant="outline" data-testid="revoke-webhook">
          Revoke
        </Button>
      </AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>Revoke {token.label}?</AlertDialogTitle>
          <AlertDialogDescription>{REVOKE_DETAIL}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>Cancel</AlertDialogCancel>
          <AlertDialogAction variant="destructive" onClick={() => void revoke(token.id)} data-testid="confirm-revoke-webhook">
            Revoke
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}

function TokenCard({ token }: { token: MailToken }) {
  const revoked = token.revoked_ms !== null
  return (
    <li className={cn("flex flex-col gap-2 rounded-lg border p-3", revoked && "opacity-70")} data-testid="webhook-card" data-token-id={token.id}>
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-medium break-all" data-testid="webhook-label">
          {token.label}
        </span>
        {revoked ? (
          <Badge variant="destructive">Revoked {formatTime(token.revoked_ms!)}</Badge>
        ) : (
          <Badge variant="outline" data-testid="webhook-policy">
            {POLICIES[token.policy].badge}
          </Badge>
        )}
        {token.signed && <Badge variant="secondary">Signed</Badge>}
      </div>
      <code className="font-mono text-xs break-all text-muted-foreground">{token.id}</code>
      <dl className="grid grid-cols-[auto_1fr] gap-x-3 text-xs" data-testid="webhook-details">
        <dt className="text-muted-foreground">Names</dt>
        <dd className="break-all">{listText(token.scopes.aliases)}</dd>
        <dt className="text-muted-foreground">Topics</dt>
        <dd className="break-all">{listText(token.scopes.topics)}</dd>
        <dt className="text-muted-foreground">Limits</dt>
        <dd>{limitsText(token)}</dd>
        <dt className="text-muted-foreground">Created</dt>
        <dd>{formatTime(token.created_ms)}</dd>
        <dt className="text-muted-foreground">Last used</dt>
        <dd>{token.last_used_ms === null ? "Never" : formatTime(token.last_used_ms)}</dd>
      </dl>
      {!revoked && (
        <div className="flex gap-2">
          <EditWebhook token={token} />
          <RevokeWebhook token={token} />
        </div>
      )}
    </li>
  )
}

export function WebhookList() {
  const listing = useApp((state) => state.webhookListing)
  const error = useApp((state) => state.webhooksError)
  return (
    <SheetBody className="flex flex-col gap-3">
      {error && (
        <p role="alert" className="text-xs text-destructive" data-testid="webhooks-error">
          {error}
        </p>
      )}
      {listing?.kind === "off" && <p className="text-muted-foreground">{MESSAGING_OFF}</p>}
      {listing?.kind === "listed" && listing.tokens.length === 0 && <p className="text-muted-foreground">{NO_WEBHOOKS}</p>}
      {listing?.kind === "listed" && listing.tokens.length > 0 && (
        <ul className="flex flex-col gap-3">
          {listing.tokens.map((token) => (
            <TokenCard key={token.id} token={token} />
          ))}
        </ul>
      )}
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
        <SheetHeader>
          <div className="flex items-center gap-1">
            <SheetTitle>Webhooks</SheetTitle>
            <SheetClose asChild>
              <HelpButton topic="webhooks" label="Webhooks" />
            </SheetClose>
          </div>
          <SheetDescription>{WEBHOOKS_DETAIL}</SheetDescription>
        </SheetHeader>
        <WebhookList />
        {on && (
          <SheetFooter>
            <CreateWebhook />
          </SheetFooter>
        )}
      </SheetContent>
    </Sheet>
  )
}
