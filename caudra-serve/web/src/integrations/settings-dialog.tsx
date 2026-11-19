import { useId, useState, type FormEvent } from "react"
import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle, AlertDialogTrigger } from "#web/components/ui/alert-dialog"
import { useApp } from "@/store"
import { ExternalLink, IntegrationFailure } from "./parts"
import { integrationIcon } from "./registry"
import type { Connection, Descriptor } from "@/integrations/schema"
import { useIntegrations } from "./use-integrations"
import { normalizeHost } from "@/integrations/connection"

export const DISCONNECT_WARNING = "Caudra deletes the saved connection and its credentials. To use this service again, connect again."
export const SECURE_CONTEXT_REQUIRED = "Use HTTPS, localhost, or a Tailscale address to send a token. This page is not a secure context, so Caudra will not send your credentials."
const CONTROL = "pointer-coarse:min-h-11"

export function tokenHelpUrl(template: string | null, host: string): string | null {
  if (!template?.includes("{host}")) return template
  const name = normalizeHost(host)
  if (!name) return null
  try {
    const url = new URL(`https://${name}`)
    if (url.username || url.password || url.pathname !== "/" || url.search || url.hash) return null
    return template.replaceAll("{host}", name)
  } catch { return null }
}

export function ConnectForm({ descriptor }: { descriptor: Descriptor }) {
  const id = useId()
  const client = useApp(state => state.integrationsClient)
  const refresh = useApp(state => state.refreshIntegrations)
  const tailnet = useApp(state => state.integrations?.tailnet ?? false)
  const refused = !window.isSecureContext && !tailnet && descriptor.fields.some(field => field.secret)
  const [source, setSource] = useState(descriptor.sources[0] ?? "token")
  const [host, setHost] = useState(descriptor.fixed_host ?? descriptor.default_host ?? "")
  const tokenUrl = tokenHelpUrl(descriptor.token_url, descriptor.fixed_host ?? host)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>(null)
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    const form = event.currentTarget
    setError(null)
    if (source === "token" && refused) {
      setError(new Error(SECURE_CONTEXT_REQUIRED))
      return
    }
    const data = new FormData(form)
    const fields = source === "token" ? Object.fromEntries(descriptor.fields.map(field => [field.id, String(data.get(`field:${field.id}`) ?? "")])) : {}
    const host = descriptor.fixed_host ?? String(data.get("host") ?? "").trim()
    for (const input of form.querySelectorAll<HTMLInputElement>('input[type="password"]')) input.value = ""
    setBusy(true)
    try {
      await client.connect({ integration: descriptor.id, host, source, fields })
      form.reset()
      setHost(descriptor.fixed_host ?? descriptor.default_host ?? "")
      await refresh()
    } catch (error) { setError(error) }
    finally { setBusy(false) }
  }
  return <form onSubmit={event => { void submit(event) }} className="space-y-3">
    {descriptor.fixed_host !== null ? <p className="text-sm text-muted-foreground">Connects to {descriptor.fixed_host}</p> : <div className="space-y-1">
      <label htmlFor={`${id}-host`} className="text-sm">{descriptor.host_label}</label>
      <Input id={`${id}-host`} name="host" defaultValue={descriptor.default_host ?? ""} onChange={event => setHost(event.target.value)} placeholder={descriptor.host_placeholder} required disabled={busy} className={CONTROL} autoCapitalize="none" spellCheck={false} />
    </div>}
    {descriptor.sources.length > 1 && <fieldset disabled={busy} className="space-y-1">
      <legend className="text-sm">Connect with</legend>
      {descriptor.sources.map(value => <label key={value} className="flex min-h-8 items-center gap-2 text-sm pointer-coarse:min-h-11">
        <input type="radio" name={`${id}-source`} value={value} checked={source === value} onChange={() => setSource(value)} />
        {value === "cli" ? `Use this machine's ${descriptor.cli_name ?? "CLI"} login` : "Token"}
      </label>)}
    </fieldset>}
    {source === "token" && <>
      {descriptor.fields.map(field => <div key={field.id} className="space-y-1">
        <label htmlFor={`${id}-${field.id}`} className="text-sm">{field.label}</label>
        <Input id={`${id}-${field.id}`} name={`field:${field.id}`} type={field.secret ? "password" : "text"} placeholder={field.placeholder} required disabled={busy} autoComplete="off" className={CONTROL} />
      </div>)}
      {tokenUrl && <ExternalLink url={tokenUrl}>Create a token</ExternalLink>}
      {refused && <p className="text-sm text-muted-foreground">{SECURE_CONTEXT_REQUIRED}</p>}
    </>}
    {error !== null && <IntegrationFailure error={error} />}
    <Button type="submit" disabled={busy || descriptor.sources.length === 0} className={CONTROL}>{busy ? "Connecting…" : "Connect"}</Button>
  </form>
}

function ConnectionRow({ connection }: { connection: Connection }) {
  const client = useApp(state => state.integrationsClient)
  const refresh = useApp(state => state.refreshIntegrations)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>(null)
  const run = async (operation: () => Promise<unknown>) => {
    setBusy(true)
    setError(null)
    try { await operation(); await refresh() }
    catch (error) { setError(error) }
    finally { setBusy(false) }
  }
  return <li className="space-y-2 rounded-md border p-3">
    <div className="flex flex-wrap items-center gap-2"><span>{connection.host}</span><Badge variant="secondary">{connection.status}</Badge></div>
    {connection.account && <p className="text-sm">{connection.account.login}</p>}
    {connection.detail && <p className="text-sm text-muted-foreground">{connection.detail}</p>}
    {error !== null && <IntegrationFailure error={error} />}
    <div className="flex gap-2">
      <Button variant="outline" disabled={busy} className={CONTROL} onClick={() => { void run(() => client.probe(connection.id)) }}>Recheck</Button>
      <AlertDialog>
        <AlertDialogTrigger asChild><Button variant="destructive" disabled={busy} className={CONTROL}>Disconnect</Button></AlertDialogTrigger>
        <AlertDialogContent>
          <AlertDialogHeader><AlertDialogTitle>Disconnect {connection.host}?</AlertDialogTitle><AlertDialogDescription>{DISCONNECT_WARNING}</AlertDialogDescription></AlertDialogHeader>
          <AlertDialogFooter><AlertDialogCancel className={CONTROL}>Cancel</AlertDialogCancel><AlertDialogAction variant="destructive" className={CONTROL} onClick={() => { void run(() => client.disconnect(connection.id)) }}>Disconnect</AlertDialogAction></AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  </li>
}

function IntegrationsSettings() {
  const { data, error, refresh } = useIntegrations()
  return <div className="space-y-6">
    {error && <><IntegrationFailure error={error} /><Button variant="outline" onClick={() => { void refresh() }}>Retry</Button></>}
    {!data && !error && <p role="status">Loading integrations…</p>}
    {data?.integrations.map(descriptor => {
      const Icon = integrationIcon(descriptor.id)
      return <section key={descriptor.id} className="space-y-3">
        <h3 className="flex items-center gap-2 font-medium"><Icon aria-hidden className="size-4" />{descriptor.name}</h3>
        <ul className="space-y-2">{data.connections.filter(connection => connection.integration === descriptor.id).map(connection => <ConnectionRow key={connection.id} connection={connection} />)}</ul>
        <ConnectForm descriptor={descriptor} />
      </section>
    })}
  </div>
}

export default function IntegrationsDialog({ open, onOpenChange, onCloseAutoFocus }: { open: boolean; onOpenChange: (open: boolean) => void; onCloseAutoFocus: (event: Event) => void }) {
  return <Dialog open={open} onOpenChange={onOpenChange}>
    <DialogContent className="sm:max-w-lg" onCloseAutoFocus={onCloseAutoFocus}>
      <DialogHeader><DialogTitle>Integrations</DialogTitle><DialogDescription>Connect services on the machine running this server. Credentials stay on that machine.</DialogDescription></DialogHeader>
      <DialogBody>{open && <IntegrationsSettings />}</DialogBody>
    </DialogContent>
  </Dialog>
}
