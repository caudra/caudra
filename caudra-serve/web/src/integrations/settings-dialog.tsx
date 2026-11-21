import { useId, useState, type FormEvent } from "react"
import { CircleCheckIcon, CircleDashedIcon, CloudOffIcon, GlobeIcon, KeyRoundIcon, PlusIcon, RefreshCwIcon, UnplugIcon, type LucideIcon } from "lucide-react"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { ListCard, RowMenu } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill, type PillTone } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { useApp } from "@/store"
import { ExternalLink, IntegrationFailure } from "./parts"
import { integrationIcon } from "./registry"
import type { Connection, Descriptor } from "@/integrations/schema"
import { useIntegrations } from "./use-integrations"
import { normalizeHost } from "@/integrations/connection"

export const INTEGRATIONS_DETAIL = "Services this server connects to. Credentials stay on its machine."
export const DISCONNECT_WARNING = "Caudra deletes the saved connection and its credentials. To use this service again, connect again."
export const SECURE_CONTEXT_REQUIRED = "Use HTTPS, localhost, or a Tailscale address to send a token. This page is not a secure context, so Caudra will not send your credentials."
export const ADD_CONNECTION = "Add connection"
export const NOT_CONNECTED = "Not connected"
export const CHECKING = "Checking…"
export const CONNECTION_PILLS: Record<Connection["status"], { tone: PillTone; icon: LucideIcon; label: string }> = {
  connected: { tone: "ok", icon: CircleCheckIcon, label: "Connected" },
  unauthorized: { tone: "error", icon: KeyRoundIcon, label: "Not authorized" },
  unreachable: { tone: "warn", icon: CloudOffIcon, label: "Unreachable" },
  unchecked: { tone: "muted", icon: CircleDashedIcon, label: "Not checked" },
}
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

/** The form that connects `descriptor`'s service. `onDone` hides it, after a connection or on Cancel. */
export function ConnectForm({ descriptor, onDone }: { descriptor: Descriptor; onDone?: () => void }) {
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
      onDone?.()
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
    <div className="flex gap-2">
      <Button type="submit" disabled={busy || descriptor.sources.length === 0} className={CONTROL}>{busy ? "Connecting…" : "Connect"}</Button>
      {onDone && <Button type="button" variant="ghost" disabled={busy} className={CONTROL} onClick={onDone}>Cancel</Button>}
    </div>
  </form>
}

function ConnectionRow({ connection }: { connection: Connection }) {
  const client = useApp(state => state.integrationsClient)
  const refresh = useApp(state => state.refreshIntegrations)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>(null)
  const [disconnecting, setDisconnecting] = useState(false)
  const { tone, icon, label } = CONNECTION_PILLS[connection.status]
  const failing = connection.status === "unauthorized" || connection.status === "unreachable"
  const run = async (operation: () => Promise<unknown>) => {
    setBusy(true)
    setError(null)
    try { await operation(); await refresh() }
    catch (error) { setError(error) }
    finally { setBusy(false) }
  }
  const recheck = () => { void run(() => client.probe(connection.id)) }
  return <ListCard
    icon={GlobeIcon}
    title={connection.host}
    pills={<StatusPill size="sm" tone={tone} icon={icon} spin={busy} label={busy ? CHECKING : label} />}
    meta={connection.account && <span>{connection.account.login}</span>}
    menu={<RowMenu label={`Actions for ${connection.host}`} actions={[
      { label: "Recheck", icon: RefreshCwIcon, onSelect: recheck, disabled: busy },
      { label: "Disconnect…", icon: UnplugIcon, onSelect: () => setDisconnecting(true), destructive: true, disabled: busy, movesFocus: true },
    ]} />}
  >
    {(failing || connection.detail) && <div className="mt-2"><Notice tone={failing ? "warning" : "info"}>
      {connection.detail && <p>{connection.detail}</p>}
      {failing && <Button size="xs" variant="outline" className="self-start pointer-coarse:min-h-11" disabled={busy} onClick={recheck}><RefreshCwIcon />Recheck</Button>}
    </Notice></div>}
    {error !== null && <div className="mt-2"><IntegrationFailure error={error} /></div>}
    <ConfirmAction open={disconnecting} onOpenChange={setDisconnecting} title={`Disconnect ${connection.host}?`} detail={DISCONNECT_WARNING} confirm="Disconnect" onConfirm={() => { void run(() => client.disconnect(connection.id)) }} />
  </ListCard>
}

function ServiceCard({ descriptor, connections }: { descriptor: Descriptor; connections: Connection[] }) {
  const [adding, setAdding] = useState(false)
  const Icon = integrationIcon(descriptor.id)
  return <section aria-label={descriptor.name} className="flex flex-col gap-3 rounded-xl border p-3">
    <div className="flex min-h-8 flex-wrap items-center gap-2">
      <span aria-hidden className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-muted text-muted-foreground"><Icon className="size-4" /></span>
      <h3 className="font-medium">{descriptor.name}</h3>
      {connections.length === 0 && <StatusPill size="sm" label={NOT_CONNECTED} />}
      {!adding && <Button size="sm" variant="outline" className="ml-auto pointer-coarse:min-h-11 pointer-coarse:min-w-11" title={ADD_CONNECTION} onClick={() => setAdding(true)}><PlusIcon /><span className="max-sm:sr-only">{ADD_CONNECTION}</span></Button>}
    </div>
    {connections.length > 0 && <ul className="flex flex-col gap-2">{connections.map(connection => <ConnectionRow key={connection.id} connection={connection} />)}</ul>}
    {adding && <div className="animate-in fade-in-0 slide-in-from-top-1 duration-200 motion-reduce:animate-none"><ConnectForm descriptor={descriptor} onDone={() => setAdding(false)} /></div>}
  </section>
}

function IntegrationsSettings() {
  const { data, error, refresh } = useIntegrations()
  return <div className="flex flex-col gap-3">
    {error && <><IntegrationFailure error={error} /><Button variant="outline" className="self-start" onClick={() => { void refresh() }}>Retry</Button></>}
    {!data && !error && <p role="status" className="text-muted-foreground">Loading integrations…</p>}
    {data?.integrations.map(descriptor => <ServiceCard key={descriptor.id} descriptor={descriptor} connections={data.connections.filter(connection => connection.integration === descriptor.id)} />)}
  </div>
}

export default function IntegrationsDialog({ open, onOpenChange, onCloseAutoFocus }: { open: boolean; onOpenChange: (open: boolean) => void; onCloseAutoFocus: (event: Event) => void }) {
  return <Dialog open={open} onOpenChange={onOpenChange}>
    <DialogContent className="sm:max-w-lg" onCloseAutoFocus={onCloseAutoFocus}>
      <DialogHeader><DialogTitle>Integrations</DialogTitle><DialogDescription>{INTEGRATIONS_DETAIL}</DialogDescription></DialogHeader>
      <DialogBody>{open && <IntegrationsSettings />}</DialogBody>
    </DialogContent>
  </Dialog>
}
