import { lazy, Suspense, useEffect, useState, type ReactNode } from "react"
import { EyeIcon, PencilIcon, PlusIcon, TextCursorInputIcon, Trash2Icon } from "lucide-react"

import { Notice } from "#web/components/surfaces/notice"
import { RefreshButton, ResourceHeader } from "#web/components/surfaces/panel-header"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { DialogHelpTitle } from "#web/docs/help-button"
import { NodeHubProviderAccounts } from "#web/hub-provider-accounts/node-assignment"
import { MachineProviderAccounts } from "#web/provider-accounts/panel"
import { ProviderAccountPools, type PoolCardSlot, type PoolDefinition } from "#web/provider-accounts/pools"
import { RenameProviderDialog } from "#web/providers/rename-provider-dialog"
import { QuotaFocusScope, type QuotaFound } from "#web/attention/quota-focus"
import { providerAccountName } from "@/provider-accounts/usage"
import { useFleetProviderAccounts } from "@/headless/use-provider-accounts"
import { useProviders, type ProviderManager } from "@/headless/use-providers"
import type { ProviderAccounts } from "@/provider-accounts/api"
import type { FleetHubProviderAccount } from "@/hub-provider-accounts/api"
import { usedBy } from "@/hub-provider-accounts/text"
import { errorMessage } from "@/lib/error-message"
import { SELF_NODE, shortNodeId, type NodeId } from "@/lib/node"
import { LOADING_PROVIDER_ACCOUNTS, PROVIDER_ACCOUNTS_NOT_READ, REVOKED_PROVIDER_ACCOUNTS } from "@/nodes/fleet"
import { listedNodes, useApp } from "@/store"
import type { Provider, FormBody } from "@/providers/api"
import { definedBy, deleteDetail, deleteTitle, fieldLabel, P, PROVIDERS } from "@/providers/text"

export const PROVIDER_ACCOUNTS_NOT_READ_AGAIN = "Caudra could not read the accounts again. The page shows them as last read and keeps your unsaved changes."
const NODE_PROVIDERS_DETAIL = "Manage provider definitions and account selection on this node. Change shared accounts on the hub."
const Editor = lazy(() => import("#web/providers/provider-editor").then((m) => ({ default: m.ProviderEditor })))
const kinds = ["custom", "builtin", "hub_defined"] as const

type Action = { type: "edit" | "delete"; slug: string } | { type: "add" } | null

function Problem({ manager }: { manager: ProviderManager }) {
  return manager.error && <Notice role="alert" tone="danger">{manager.error} <Button size="sm" variant="outline" disabled={manager.busy} onClick={() => void manager.reload()}>{P.reload}</Button></Notice>
}

function Add({ manager, close, added }: { manager: ProviderManager; close: () => void; added: (slug: string) => void }) {
  const [slug, setSlug] = useState("")
  const [name, setName] = useState("")
  const [url, setUrl] = useState("")
  const [protocol, setProtocol] = useState<NonNullable<FormBody["protocol"]>>("openai")
  const choices = manager.data?.schema.provider.find((f) => f.name === "protocol")?.choices ?? []
  const taken = manager.data?.providers.some((p) => p.slug === slug.trim())
  const save = async () => {
    if (!taken && await manager.save(slug.trim(), { display_name: name.trim(), protocol, base_url: url.trim() })) added(slug.trim())
  }
  return <Dialog open onOpenChange={(open) => { if (!open && !manager.busy) close() }}><DialogContent><DialogHeader><DialogHelpTitle topic="providers-editor">{P.add}</DialogHelpTitle><DialogDescription>{P.newDetail}</DialogDescription></DialogHeader>
    <form className="contents" onSubmit={(e) => { e.preventDefault(); void save() }}><DialogBody className="space-y-3">
      <label className="block">{P.slug}<Input required value={slug} onChange={(e) => setSlug(e.target.value)} /></label>{taken && <Notice role="alert" tone="danger">{P.taken}</Notice>}
      <label className="block">{fieldLabel("display_name")}<Input required value={name} onChange={(e) => setName(e.target.value)} /></label>
      <label className="block">{fieldLabel("protocol")}<select className="block h-9 w-full rounded-md border bg-background px-2" value={protocol} onChange={(e) => setProtocol(e.target.value as typeof protocol)}>{choices.map((p) => <option key={p}>{p}</option>)}</select></label>
      <label className="block">{fieldLabel("base_url")}<Input required type="url" value={url} onChange={(e) => setUrl(e.target.value)} /></label><Problem manager={manager} />
    </DialogBody><DialogFooter><Button type="submit" disabled={manager.busy || manager.stale || taken || !slug.trim() || !name.trim() || !url.trim()}>{P.add}</Button></DialogFooter></form>
  </DialogContent></Dialog>
}

function Delete({ entry, manager, close, done }: { entry: Provider; manager: ProviderManager; close: () => void; done: () => void }) {
  const [providerAccounts, setProviderAccounts] = useState(false)
  return <Dialog open onOpenChange={(open) => { if (!open && !manager.busy) close() }}><DialogContent><DialogHeader><DialogHelpTitle topic="providers-editor">{deleteTitle(entry.display_name)}</DialogHelpTitle><DialogDescription>{deleteDetail(entry.slug)}</DialogDescription></DialogHeader>
    <DialogBody className="space-y-3"><label className="flex items-center gap-2"><Checkbox checked={providerAccounts} disabled={!entry.saved_provider_accounts} onCheckedChange={(c) => setProviderAccounts(c === true)} />{P.deleteProviderAccounts}</label><Problem manager={manager} /></DialogBody>
    <DialogFooter><Button variant="outline" disabled={manager.busy} onClick={close}>{P.cancel}</Button><Button variant="destructive" disabled={manager.busy || manager.stale} onClick={async () => { if (await manager.remove(entry.slug, providerAccounts)) done() }}>{P.delete}</Button></DialogFooter>
  </DialogContent></Dialog>
}

/** The dialogs that add, edit and delete definitions, `open` to show one, and whether the page should show the
 * manager's error itself, as no open dialog does. */
function useDefinitionDialogs(manager: ProviderManager, onChanged?: () => void) {
  const [action, setAction] = useState<Action>(null)
  const open = (next: Action) => { manager.clearError(); setAction(next) }
  const close = () => open(null)
  const changed = () => { close(); void manager.reload(); onChanged?.() }
  const selected = action && action.type !== "add" ? manager.data?.providers.find((p) => p.slug === action.slug) : undefined
  const dialogs = <>
    {action?.type === "add" && <Add manager={manager} close={close} added={(slug) => { void manager.reload(); open({ type: "edit", slug }) }} />}
    {selected && action?.type === "edit" && <Suspense fallback={null}><Editor key={selected.slug} manager={manager} entry={selected} close={close} saved={changed} /></Suspense>}
    {selected && action?.type === "delete" && <Delete manager={manager} entry={selected} close={close} done={changed} />}
  </>
  return { open, dialogs, pageProblem: !action || (action.type !== "add" && !selected) }
}

/** A definition's lines under its name and its buttons: Edit and Delete where the machine writes it, View where not,
 * and Rename for a custom provider when `rename` is given. */
function definitionOf(entry: Provider, manager: ProviderManager, open: (action: Action) => void, summary: string | null, editLabel = P.edit, rename?: (entry: Provider) => void): PoolDefinition {
  const writable = manager.data?.writable === true && entry.kind !== "hub_defined"
  const custom = entry.kind === "custom" && writable
  return {
    details: <>
      <span className="break-all font-mono">{entry.slug}</span>
      {entry.kind === "hub_defined" && <span>{definedBy(entry.hub)}</span>}
      {summary && <span>{summary}</span>}
    </>,
    actions: <div className="ml-auto flex flex-wrap items-center justify-end gap-2">
      <Button size="sm" variant="outline" disabled={manager.busy} onClick={() => open({ type: "edit", slug: entry.slug })}>{writable ? <><PencilIcon />{editLabel}</> : <><EyeIcon />{P.view}</>}</Button>
      {custom && rename && <Button size="sm" variant="ghost" disabled={manager.busy || manager.stale} onClick={() => rename(entry)} data-testid="rename-provider"><TextCursorInputIcon />{P.rename}</Button>}
      {custom && <Button size="sm" variant="ghost" className="text-destructive hover:text-destructive" disabled={manager.busy || manager.stale} onClick={() => open({ type: "delete", slug: entry.slug })}><Trash2Icon />{P.delete}</Button>}
    </div>,
  }
}

/** A provider with no accounts on this machine: its name, definition, and buttons on one line. */
function DefinitionRow({ entry, definition }: { entry: Provider; definition: PoolDefinition }) {
  return <div data-provider={entry.slug} className="flex flex-wrap items-center gap-2 border-b py-2">
    <div className="mr-auto flex min-w-0 flex-col"><p className="font-medium">{entry.display_name}</p><div className="flex flex-col text-xs text-muted-foreground">{definition.details}</div></div>
    {definition.actions}
  </div>
}

interface ProviderUsage {
  own: ProviderAccounts | null
  providerAccounts: FleetHubProviderAccount[] | null
}

function usageFor(slug: string, usage: ProviderUsage | null, label: (id: string) => string) {
  if (!usage?.providerAccounts) return null
  const fleet = usage.providerAccounts.filter((c) => c.provider === slug)
  const own = usage.own?.providers.find((p) => p.provider === slug)?.accounts
  const usable = own?.some((c) => c.hub_provider_account === undefined && !c.lend_only && (c.state === "healthy" || c.state === "low"))
  const on = fleet.some((c) => c.kind === "keyless") || (usage.own === null ? null : usable === true)
  return usedBy(on, [...new Set(fleet.flatMap((c) => c.nodes))].map(label))
}

function useNodeLabel() {
  const nodes = useApp(listedNodes)
  return (id: string) => nodes.find((n) => n.id === id)?.label ?? shortNodeId(id)
}

/** The custom providers the hub defines, which its Providers page lists after the accounts it lends. */
export function HubCustomProviders({ usage, added, changed }: { usage: ProviderUsage; added: string | null; changed: () => void }) {
  const manager = useProviders(SELF_NODE)
  const { open, dialogs, pageProblem } = useDefinitionDialogs(manager, changed)
  const label = useNodeLabel()
  const data = manager.data
  if (!data) return manager.unsupported ? null : manager.error ? <Problem manager={manager} /> : <p role="status">{P.loading}</p>
  const entries = data.providers.filter((p) => p.kind === "custom")
  return <section aria-label={P.customProviders} className="flex flex-col gap-4">
    {pageProblem && <Problem manager={manager} />}
    <section aria-label={P.custom}><Sticky className="-mx-4 -mt-1 -mb-0.25 px-4 py-1"><h2 className="font-semibold">{P.customProviders}</h2></Sticky>
      {entries.length === 0 && <p className="text-sm text-muted-foreground">{P.empty}</p>}
      {entries.map((entry) => <DefinitionRow key={entry.slug} entry={entry} definition={definitionOf(entry, manager, open, usageFor(entry.slug, usage, label), added === entry.slug ? P.options : P.edit)} />)}
    </section>
    {dialogs}
  </section>
}

/**
 * A machine's providers, each with its accounts: a card for each provider that has accounts, which also chooses how
 * Auto picks among them, then the definitions of its `providers.toml` that have none, in three groups. The accounts are
 * read again with new readings as the page opens, and polled while it shows them. A read that fails keeps the accounts
 * last read, and with them every unsaved change. A machine that does not share its definitions still shows its
 * accounts.
 */
export function ProvidersPage({ node }: { node: NodeId }) {
  const manager = useProviders(node)
  const { nodes, busy, refresh, reload } = useFleetProviderAccounts(true, node, true)
  const revoked = useApp((state) => listedNodes(state).some((listed) => listed.id === node && listed.revoked_at !== null))
  const row = nodes?.find((shown) => shown.node === node)
  const read = row?.problem === null && row.providerAccounts?.revision !== undefined && row.providerAccounts.providers.length > 0 ? row.providerAccounts : null
  const [held, setHeld] = useState<ProviderAccounts | null>(null)
  if (read !== null && read !== held) setHeld(read)
  const unread = row !== undefined && row.problem !== null
  const changeable = revoked ? null : (read ?? (unread ? held : null))
  const status = nodes === null ? LOADING_PROVIDER_ACCOUNTS : revoked ? REVOKED_PROVIDER_ACCOUNTS : PROVIDER_ACCOUNTS_NOT_READ
  const { open, dialogs, pageProblem } = useDefinitionDialogs(manager)
  const [renaming, setRenaming] = useState<Provider | null>(null)
  const refreshModels = useApp((state) => state.refreshModels)
  const usage = useHubUsage(node === SELF_NODE && manager.data !== null, manager.data?.revision, row?.providerAccounts ?? null)
  const label = useNodeLabel()
  const data = manager.data
  const rename = (entry: Provider) => { manager.clearError(); setRenaming(entry) }
  const renamed = () => { void manager.reload(); void reload(); void refreshModels({ node }) }
  const definition = (entry: Provider) => definitionOf(entry, manager, open, node === SELF_NODE && entry.kind === "custom" ? usageFor(entry.slug, usage.read, label) : null, P.edit, rename)
  const defined = new Map(data?.providers.map((entry) => [entry.slug, entry]))
  const cardDefinition = (slug: string): PoolDefinition | undefined => {
    const entry = defined.get(slug)
    if (!entry) return undefined
    const { details, actions } = definition(entry)
    return { details: <>{details}{entry.kind !== "hub_defined" && <span>{P[entry.kind]}</span>}</>, actions }
  }
  /** Cards first, in the order the accounts list them, so a card keeps its place once the definitions arrive. */
  const providers = (card: PoolCardSlot, unsaved: boolean): ReactNode => <>
    {renaming && <RenameProviderDialog key={renaming.slug} manager={manager} entry={renaming} unsaved={unsaved} close={() => setRenaming(null)} renamed={renamed} />}
    {changeable?.providers.map((pool) => card(pool, cardDefinition(pool.provider)))}
    {data && kinds.map((kind) => {
      const entries = data.providers.filter((entry) => entry.kind === kind)
      const rest = entries.filter((entry) => !changeable?.providers.some((pool) => pool.provider === entry.slug))
      if (entries.length > 0 && rest.length === 0) return null
      return <section key={kind} aria-label={P[kind]}><Sticky className="-mx-4 -mt-1 -mb-0.25 px-4 py-1"><h2 className="font-semibold">{P[kind]}</h2></Sticky>
        {entries.length === 0 && <p className="text-sm text-muted-foreground">{P.empty}</p>}
        {rest.map((entry) => <DefinitionRow key={entry.slug} entry={entry} definition={definition(entry)} />)}
      </section>
    })}
  </>
  const listing = changeable ?? row?.providerAccounts ?? null
  const find = (provider: string, account: string): QuotaFound | null => {
    if (listing) return findAccount(listing, provider, account)
    if (nodes === null || (row !== undefined && row.problem === null)) return null
    return "unread"
  }
  return <section aria-label={PROVIDERS} className="flex flex-col gap-4" data-testid="node-providers">
    <ResourceHeader description={NODE_PROVIDERS_DETAIL}>
      <RefreshButton busy={busy} refresh={() => { void refresh(); if (!manager.busy) void manager.reload() }} testId="node-providers-refresh" />
      {data?.writable && <Button size="sm" className="pointer-coarse:min-h-11" disabled={manager.busy || manager.stale} onClick={() => open({ type: "add" })}><PlusIcon />{P.add}</Button>}
    </ResourceHeader>
    <QuotaFocusScope scope={node} find={find} refresh={() => void refresh()}>
      {data && !data.writable && <Notice tone="info">Provider definitions are read-only on this node.</Notice>}
      {usage.error && <Notice tone="warning" role="alert">{usage.error}</Notice>}
      {pageProblem && !renaming && <Problem manager={manager} />}
      {manager.unsupported && <p className="text-sm text-muted-foreground">{P.unsupported}</p>}
      {!data && !manager.unsupported && !manager.error && <p role="status" className="text-muted-foreground">{P.loading}</p>}
      {unread && changeable && <Notice tone="warning" data-testid="provider-accounts-not-read-again">{PROVIDER_ACCOUNTS_NOT_READ_AGAIN}</Notice>}
      {!changeable && (row ? <MachineProviderAccounts row={row} named={false} /> : <p role="status" className="text-muted-foreground" data-testid="node-provider-accounts-status">{status}</p>)}
      <ProviderAccountPools node={node} providerAccounts={changeable} reload={reload} renamed={() => void manager.reload()}>{providers}</ProviderAccountPools>
      {node !== SELF_NODE && !revoked && <NodeHubProviderAccounts node={node} />}
      {dialogs}
    </QuotaFocusScope>
  </section>
}

/** Whether `listing` shows `account` of `provider`, by the name it lists, or only the provider. */
function findAccount(listing: ProviderAccounts, provider: string, account: string): QuotaFound {
  const pool = listing.providers.find((listed) => listed.provider === provider)
  if (!pool) return "missing"
  return pool.accounts.some((listed) => providerAccountName(listed) === account) ? "account" : "provider"
}

/** On the hub's own page, who uses each custom provider's accounts: the hub's accounts that `own` lists, and the
 * nodes the hub lends them to, read once `active` and again at each new `revision` of the definitions. */
function useHubUsage(active: boolean, revision: string | undefined, own: ProviderAccounts | null) {
  const fleet = useApp((s) => s.quotaFleet)
  const [lent, setLent] = useState<FleetHubProviderAccount[] | null>(null)
  const [error, setError] = useState<string | null>(null)
  useEffect(() => {
    if (!active) return
    const cancel = new AbortController()
    fleet(cancel.signal).then(
      (read) => { if (!cancel.signal.aborted) { setLent(read.provider_accounts); setError(null) } },
      (cause) => { if (!cancel.signal.aborted) setError(errorMessage(cause)) },
    )
    return () => cancel.abort()
  }, [fleet, active, revision])
  return { read: { providerAccounts: lent, own }, error }
}
