import { useId, useState, type FormEvent } from "react"
import { CircleCheckIcon, CircleDashedIcon, CloudOffIcon, KeyRoundIcon, PlusIcon, RefreshCwIcon, UnplugIcon, type LucideIcon } from "lucide-react"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { RowMenu } from "#web/components/surfaces/list-card"
import { StatusPill, type PillTone } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { HelpButton, type HelpTopic } from "#web/docs/help-button"
import { AccessFailure, ItemAccess, useItemAccess, type AccessList } from "#web/spaces/item-access"
import { cn } from "cn"
import { useApp } from "@/store"
import type { ConnectionCheck } from "@/store/integrations"
import { ExternalLink, IntegrationFailure } from "#web/integrations/parts"
import { integrationIcon } from "#web/integrations/registry"
import type { Connection, Descriptor } from "@/integrations/schema"
import { useIntegrations, useRecheckOnOpen } from "#web/integrations/use-integrations"
import { normalizeHost } from "@/integrations/connection"

export const DISCONNECT_WARNING = "Caudra deletes the saved connection and its credentials. To use this service again, connect again."
export const SECURE_CONTEXT_REQUIRED = "Use HTTPS, localhost, or a Tailscale address to send a token. This page is not a secure context, so Caudra will not send your credentials."
export const ADD_CONNECTION = "Add connection"
export const NOT_CONNECTED = "Not connected"
export const CHECKING = "Checking…"
const NETWORK = "credentials and the network"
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
      {refused && <p className="flex items-start gap-1 text-sm text-muted-foreground">{SECURE_CONTEXT_REQUIRED}<HelpButton topic="integrations-network" label={NETWORK} className="-mt-1 shrink-0" /></p>}
    </>}
    {error !== null && <IntegrationFailure error={error} />}
    <div className="flex gap-2">
      <Button type="submit" disabled={busy || descriptor.sources.length === 0} className={CONTROL}>{busy ? "Connecting…" : "Connect"}</Button>
      {onDone && <Button type="button" variant="ghost" disabled={busy} className={CONTROL} onClick={onDone}>Cancel</Button>}
    </div>
  </form>
}

/** Services whose own part of the integrations docs a help button opens. */
export const SERVICE_HELP: Partial<Record<string, HelpTopic>> = { github: "github", gitlab: "gitlab", gitea: "gitea", forgejo: "gitea", codeberg: "gitea", jira: "jira" }

const connectionItem = ({ integration, account, host }: Connection) => `${integration}:${account ? `${account.login} on ${host}` : host}`

/** One saved connection as a row of its service's list: its host and account, its state, and any problem inline. */
function ConnectionRow({ connection, check, access }: { connection: Connection; check: ConnectionCheck | undefined; access: AccessList }) {
  const client = useApp(state => state.integrationsClient)
  const refresh = useApp(state => state.refreshIntegrations)
  const [running, setRunning] = useState(false)
  const [error, setError] = useState<unknown>(null)
  const [disconnecting, setDisconnecting] = useState(false)
  const busy = running || check?.state === "checking"
  const { tone, icon, label } = CONNECTION_PILLS[connection.status]
  const failing = connection.status === "unauthorized" || connection.status === "unreachable"
  const run = async (operation: () => Promise<unknown>) => {
    setRunning(true)
    setError(null)
    try { await operation(); await refresh() }
    catch (error) { setError(error) }
    finally { setRunning(false) }
  }
  const recheck = () => { void run(() => client.probe(connection.id)) }
  return <li className="flex flex-col gap-1.5 px-3 py-2.5" data-testid="integration-connection">
    <div className="flex min-h-8 flex-wrap items-center gap-x-2 gap-y-1">
      <span className="min-w-0 truncate font-medium">{connection.host}</span>
      {connection.account && <span className="min-w-0 truncate text-sm text-muted-foreground">{connection.account.login}</span>}
      <span className="ml-auto flex items-center gap-1">
        <StatusPill size="sm" tone={busy ? "muted" : tone} icon={busy ? RefreshCwIcon : icon} spin={busy} label={busy ? CHECKING : label} />
        <RowMenu label={`Actions for ${connection.host}`} actions={[
          { label: "Recheck", icon: RefreshCwIcon, onSelect: recheck, disabled: busy },
          { label: "Disconnect…", icon: UnplugIcon, onSelect: () => setDisconnecting(true), destructive: true, disabled: busy, movesFocus: true },
        ]} />
      </span>
    </div>
    {!busy && (failing || connection.detail) && <div className={cn("flex flex-wrap items-center gap-2 text-sm", failing ? "text-amber-700 dark:text-amber-400" : "text-muted-foreground")}>
      {connection.detail && <p className="min-w-0 flex-1">{connection.detail}</p>}
      {failing && <Button size="xs" variant="outline" className="pointer-coarse:min-h-11" onClick={recheck}><RefreshCwIcon />Recheck</Button>}
    </div>}
    {error !== null ? <IntegrationFailure error={error} /> : check?.state === "failed" && <IntegrationFailure error={check.error} />}
    <ItemAccess access={access} item={connectionItem(connection)} />
    <ConfirmAction open={disconnecting} onOpenChange={setDisconnecting} title={`Disconnect ${connection.host}?`} detail={DISCONNECT_WARNING} confirm="Disconnect" onConfirm={() => { void run(() => client.disconnect(connection.id)) }} />
  </li>
}

/** A service as one surface: its name and help, its connections as rows, and the form that adds one once asked. */
function ServiceGroup({ descriptor, connections, checks, access }: { descriptor: Descriptor; connections: Connection[]; checks: Record<string, ConnectionCheck>; access: AccessList }) {
  const [adding, setAdding] = useState(false)
  const Icon = integrationIcon(descriptor.id)
  const help = SERVICE_HELP[descriptor.id]
  return <section aria-label={descriptor.name} className="overflow-hidden rounded-xl border bg-card">
    <div className="flex min-h-12 flex-wrap items-center gap-2 px-3 py-2">
      <Icon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
      <h2 className="font-medium">{descriptor.name}</h2>
      {help && <HelpButton topic={help} label={descriptor.name} className="pointer-coarse:size-11" />}
      {connections.length === 0 && <span className="text-sm text-muted-foreground">{NOT_CONNECTED}</span>}
      {!adding && <Button size="sm" variant="outline" className="ml-auto pointer-coarse:min-h-11" onClick={() => setAdding(true)}><PlusIcon />{ADD_CONNECTION}</Button>}
    </div>
    {connections.length > 0 && <ul className="divide-y border-t">{connections.map(connection => <ConnectionRow key={connection.id} connection={connection} check={checks[connection.id]} access={access} />)}</ul>}
    {adding && <div className="animate-in border-t bg-muted/30 p-3 fade-in-0 slide-in-from-top-1 duration-200 motion-reduce:animate-none"><ConnectForm descriptor={descriptor} onDone={() => setAdding(false)} /></div>}
  </section>
}

/** Every service the server knows, with its connections and a form to add one. Opening it rechecks every connection. */
export default function IntegrationsSettings() {
  const { data, error, refresh } = useIntegrations()
  const checks = useRecheckOnOpen()
  const access = useItemAccess("connection", data?.connections.map(connectionItem) ?? [])
  return <div className="flex flex-col gap-3">
    {error && <><IntegrationFailure error={error} /><Button variant="outline" className="self-start" onClick={() => { void refresh() }}>Retry</Button></>}
    {!data && !error && <p role="status" className="text-muted-foreground">Loading integrations…</p>}
    <AccessFailure lists={[access]} />
    {data?.integrations.map(descriptor => <ServiceGroup key={descriptor.id} descriptor={descriptor} connections={data.connections.filter(connection => connection.integration === descriptor.id)} checks={checks} access={access} />)}
  </div>
}
