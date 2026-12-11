import { lazy, Suspense, useEffect, useState } from "react"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { DialogHelpTitle } from "#web/docs/help-button"
import { useProviders, type ProviderManager } from "@/headless/use-providers"
import type { ProviderAccounts } from "@/provider-accounts/api"
import type { FleetHubProviderAccount } from "@/hub-provider-accounts/api"
import { usedBy } from "@/hub-provider-accounts/text"
import { errorMessage } from "@/lib/error-message"
import { SELF_NODE, shortNodeId, type NodeId } from "@/lib/node"
import { listedNodes, useApp } from "@/store"
import type { Provider, FormBody } from "@/providers/api"
import { definedBy, deleteDetail, deleteTitle, fieldLabel, P, PROVIDERS } from "@/providers/text"

const Editor = lazy(() => import("#web/providers/provider-editor").then((m) => ({ default: m.ProviderEditor })))
const kinds = ["custom", "builtin", "hub_defined"] as const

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

interface Props {
  node: NodeId
  hub?: ProviderUsage & { added: string | null; changed: () => void }
}

/** On the accounts page the same list shows just custom providers, including ones with no saved account. */
export function ProvidersPage({ node, hub }: Props) {
  const manager = useProviders(node)
  const fleet = useApp((s) => s.hubProviderAccountsClient)
  const local = useApp((s) => s.providerAccountsClient)
  const nodes = useApp(listedNodes)
  const [usage, setUsage] = useState<ProviderUsage | null>(null)
  const [usageError, setUsageError] = useState<string | null>(null)
  const readUsage = node === SELF_NODE && !hub && manager.data !== null
  useEffect(() => {
    if (!readUsage) return
    const cancel = new AbortController()
    Promise.all([fleet.fleet(cancel.signal), local.list(SELF_NODE, cancel.signal)]).then(
      ([read, own]) => { if (!cancel.signal.aborted) { setUsage({ providerAccounts: read.provider_accounts, own }); setUsageError(null) } },
      (error) => { if (!cancel.signal.aborted) setUsageError(errorMessage(error)) },
    )
    return () => cancel.abort()
  }, [fleet, local, readUsage, manager.data?.revision])
  const [action, setAction] = useState<{ type: "edit" | "delete"; slug: string } | { type: "add" } | null>(null)
  const open = (next: typeof action) => { manager.clearError(); setAction(next) }
  const close = () => open(null)
  const changed = () => { close(); void manager.reload(); hub?.changed() }
  const data = manager.data
  if (!data) return manager.unsupported ? (hub ? null : <p>{P.unsupported}</p>) : manager.error ? <Problem manager={manager} /> : <p role="status">{P.loading}</p>
  const selected = action && action.type !== "add" ? data.providers.find((p) => p.slug === action.slug) : null
  return <section aria-label={hub ? P.customProviders : PROVIDERS} className="flex flex-col gap-4">
    {usageError && <Notice tone="warning" role="alert">{usageError}</Notice>}
    {!hub && data.writable && <Button className="self-end" variant="outline" disabled={manager.busy} onClick={() => open({ type: "add" })}>{P.add}</Button>}
    {(!action || (action.type !== "add" && !selected)) && <Problem manager={manager} />}
    {(hub ? ["custom"] as const : kinds).map((kind) => {
      const entries = data.providers.filter((p) => p.kind === kind)
      return <section key={kind} aria-label={P[kind]}><h2 className="mb-1 font-semibold">{hub ? P.customProviders : P[kind]}</h2>
        {entries.length === 0 && <p className="text-sm text-muted-foreground">{P.empty}</p>}
        {entries.map((entry) => {
          const writable = data.writable && kind !== "hub_defined"
          const summary = node === SELF_NODE && kind === "custom" && usageFor(entry.slug, hub ?? usage, (id) => nodes.find((n) => n.id === id)?.label ?? shortNodeId(id))
          return <div key={entry.slug} data-provider={entry.slug} className="flex flex-wrap items-center gap-2 border-b py-2"><div className="mr-auto min-w-0"><p className="font-medium">{entry.display_name}</p><p className="break-all font-mono text-xs text-muted-foreground">{entry.slug}</p>{kind === "hub_defined" && <p>{definedBy(entry.hub)}</p>}{summary && <p className="text-xs text-muted-foreground">{summary}</p>}</div>
            <Button size="sm" variant="outline" disabled={manager.busy} onClick={() => open({ type: "edit", slug: entry.slug })}>{!writable ? P.view : hub?.added === entry.slug ? P.options : P.edit}</Button>
            {kind === "custom" && writable && <Button size="sm" variant="ghost" disabled={manager.busy} onClick={() => open({ type: "delete", slug: entry.slug })}>{P.delete}</Button>}
          </div>
        })}</section>
    })}
    {action?.type === "add" && <Add manager={manager} close={close} added={(slug) => { void manager.reload(); open({ type: "edit", slug }) }} />}
    {selected && action?.type === "edit" && <Suspense fallback={null}><Editor key={selected.slug} manager={manager} entry={selected} close={close} saved={changed} /></Suspense>}
    {selected && action?.type === "delete" && <Delete manager={manager} entry={selected} close={close} done={changed} />}
  </section>
}
