import { lazy, Suspense, useCallback, useEffect, useRef, useState, type ReactNode } from "react"
import { Link } from "@tanstack/react-router"
import { BinaryIcon, KeyRoundIcon, LoaderCircleIcon, MonitorIcon, NetworkIcon, ScaleIcon, ServerIcon, type LucideIcon } from "lucide-react"
import { cn } from "cn"

import { AttentionMark } from "#web/attention/context"
import { FOCUSED_RING, HUB_PAGE, QuotaFocusScope, useQuotaFocusAccount, useQuotaFocusPool, type QuotaFound } from "#web/attention/quota-focus"
import { QuotaWindowRow } from "#web/provider-accounts/quota-bar"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { RefreshButton } from "#web/components/surfaces/panel-header"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { PageHeader } from "#web/fleet/layout"
import { HubLoginDialog, SignInAgainDialog } from "#web/hub-provider-accounts/login-dialog"
import type { ManagedResource } from "#web/hub-provider-accounts/manage-nodes"
import { AddProviderDialog } from "#web/hub-provider-accounts/provider-dialog"
import { ItemAccess } from "#web/spaces/item-access"
import { LEND_ONLY, LEND_ONLY_DETAIL, type Thresholds } from "@/provider-accounts/usage"
import { useFleetHubProviderAccounts, useFleetHubModels, useHubOwnProviderAccounts, useHubOwnModels } from "@/headless/use-hub-provider-accounts"
import type { HubSide } from "@/headless/use-hub-assignments"
import type { FleetHubProviderAccount, FleetHubEndpoint, HubReading, QuotaReading } from "@/hub-provider-accounts/api"
import { COPILOT_REVOKE_NOTE, ENDPOINT_CLASS_LABELS, freshestReading, HUB_PROVIDER_ACCOUNT_WORDS, HUB_READER, HUB_READING_STATES, hubModelWords, hubOwnProviderAccountsFailed, hubOwnModelsFailed, isCopilot, KIND_LABELS, NEVER_LENT, NO_READING, noteText, READING_NOW, readingAgeOf, resetsAt, sendsTo, SIGN_IN_REFUSED, STALE, STALE_DETAIL, unlendableDetail, usedBy } from "@/hub-provider-accounts/text"
import { SELF_NODE, shortNodeId } from "@/lib/node"
import type { ModelClass } from "@/models/api"
import { KEY_LABELS } from "@/models/form"
import { PROVIDERS } from "@/providers/text"
import { listedNodes, useApp } from "@/store"

export const HUB_PROVIDERS_DETAIL =
  "This server keeps these accounts and lends each one to the nodes you choose under Manage nodes or on a node's Providers page. Each account shows its newest quota reading, from this server or a node that borrows it."
const ACCOUNTS = "Accounts"
export const NO_HUB_PROVIDER_ACCOUNTS = "No accounts yet. Sign in to a provider to add one."
export const LOADING_HUB_PROVIDER_ACCOUNTS = "Loading accounts…"
export const HUB_MODELS = "Decision and embedding models"
export const HUB_MODELS_DETAIL = "Models this server defines, which it can lend with their keys to a node it manages. Choose which nodes may use one with Manage nodes, or on a node's Models tab. Add or change them on"
export const OWN_MODELS = "this server's Models tab"
export const NO_HUB_MODELS = "This server has no decision or embedding models yet. Add one on its Models tab to lend it."
const LOADING_HUB_MODELS = "Loading models…"
export const MANAGE_NODES = "Manage nodes…"
const ManageNodesDialog = lazy(() => import("#web/hub-provider-accounts/manage-nodes").then((module) => ({ default: module.ManageNodesDialog })))
const HubCustomProviders = lazy(() => import("#web/providers/providers-page").then((module) => ({ default: module.HubCustomProviders })))
const ENDPOINT_ICONS: Record<ModelClass, LucideIcon> = { decisions: ScaleIcon, embeddings: BinaryIcon }

/** A node's label, or the start of its id once it is no longer paired. Lists the nodes as the page opens. */
export function useNodeLabel() {
  const listed = useApp(listedNodes)
  const refresh = useApp((state) => state.refreshNodes)
  useEffect(() => {
    void refresh()
  }, [refresh])
  return (node: string) => listed.find((shown) => shown.id === node)?.label ?? shortNodeId(node)
}

export function ResourceActions({ children }: { children: ReactNode }) {
  return <div className="ml-auto flex min-w-0 max-w-full flex-wrap items-center justify-end gap-2 empty:hidden">{children}</div>
}

/** Opens the Manage nodes dialog, loaded the first time it opens and kept so closing it returns focus here. `onOpened`
 * hears it open, so a card keeps it after a save takes the last node off a resource this server cannot lend. */
export function ManageNodes({ onOpened, ...managed }: ManagedResource & { onOpened: () => void }) {
  const [open, setOpen] = useState(false)
  const [loaded, setLoaded] = useState(false)
  const opener = useRef<HTMLButtonElement>(null)
  return (
    <>
      <Button ref={opener} size="sm" variant="outline" className="pointer-coarse:min-h-11" title={MANAGE_NODES} aria-haspopup="dialog" onClick={() => { setLoaded(true); setOpen(true); onOpened() }} data-testid="manage-nodes">
        <NetworkIcon />{MANAGE_NODES}
      </Button>
      {loaded && (
        <Suspense fallback={null}>
          <ManageNodesDialog {...managed} open={open} onOpenChange={setOpen} opener={opener} />
        </Suspense>
      )}
    </>
  )
}

/** Who read a quota, and when, over what they read. */
function Reading({ icon: Icon, reader, age, stale, children, ...props }: { icon: LucideIcon; reader: string; age?: string; stale?: boolean; children: ReactNode; "data-testid": string }) {
  return (
    <div className="flex flex-col gap-1.5" {...props}>
      <div className="flex flex-wrap items-center gap-x-1.5 gap-y-1 text-xs">
        <Icon aria-hidden className="size-3.5 text-muted-foreground" />
        <span className="font-medium">{reader}</span>
        {age && <span className="text-muted-foreground">· {age}</span>}
        {stale && <StatusPill size="sm" tone="warn" label={STALE} title={STALE_DETAIL} />}
      </div>
      {children}
    </div>
  )
}

function Windows({ providerAccount, windows, thresholds, limiting }: { providerAccount: string; windows: QuotaReading["windows"]; thresholds: Thresholds; limiting?: string | null }) {
  return windows.map((window) => <QuotaWindowRow key={window.label} providerAccount={providerAccount} label={window.label} used={window.used_percent} resetsAt={resetsAt(window)} thresholds={thresholds} limiting={limiting === window.label} />)
}

/** One node's latest reading of an account's quota, under the node's `label`. `limiting` names the window that puts
 * the account at risk. */
export function ReadingLines({ reading, label, providerAccount, thresholds, limiting }: { reading: QuotaReading; label: string; providerAccount: string; thresholds: Thresholds; limiting?: string | null }) {
  return (
    <Reading icon={MonitorIcon} reader={label} age={readingAgeOf(reading)} data-testid="hub-provider-account-reading">
      <Windows providerAccount={providerAccount} windows={reading.windows} thresholds={thresholds} limiting={limiting} />
    </Reading>
  )
}

/** What this server read itself of a subscription it stores. Its windows show only while no node read them since, and
 * it shows nothing once a node's newer reading leaves it no status or note to add. */
function HubOwnReading({ reading, freshest, providerAccount, thresholds, limiting }: { reading: HubReading; freshest: boolean; providerAccount: string; thresholds: Thresholds; limiting: string | null }) {
  const read = reading.state === "read" ? reading : null
  if (read && !freshest && !reading.reading && !read.notes?.length) return null
  return (
    <Reading icon={ServerIcon} reader={HUB_READER} age={read ? readingAgeOf(read) : undefined} stale={freshest && read?.stale} data-testid="hub-own-reading">
      {reading.reading && (
        <p role="status" className="flex items-center gap-1.5 text-xs text-muted-foreground">
          <LoaderCircleIcon aria-hidden className="size-3.5 animate-spin motion-reduce:animate-none" />
          {READING_NOW}
        </p>
      )}
      {read && freshest && <Windows providerAccount={providerAccount} windows={read.windows} thresholds={thresholds} limiting={limiting} />}
      {read?.notes?.map((note) => <p key={note.label} className="text-xs" data-testid="hub-reading-note">{noteText(note)}</p>)}
      {reading.state === "failed" && <p className="text-xs text-destructive">{reading.reason}</p>}
      {!reading.reading && (reading.state === "not_read" || reading.state === "unsupported") && <p className="text-xs text-muted-foreground">{HUB_READING_STATES[reading.state]}</p>}
    </Reading>
  )
}

function FleetProviderAccountCard({ providerAccount, label, hubSide, ownKnown, onChanged, onSigned }: { providerAccount: FleetHubProviderAccount; label: (node: string) => string; hubSide?: HubSide; ownKnown: boolean; onChanged: () => void; onSigned: () => void }) {
  const on = ownKnown ? (hubSide?.on ?? providerAccount.lend_only !== true) : null
  const refusal = providerAccount.leasable ? undefined : unlendableDetail(providerAccount.unlendable)
  const signInRefused = providerAccount.hub_reading?.state === "failed" && providerAccount.hub_reading.sign_in_refused === true
  const pills = (
    <>
      <AttentionMark path={`account:${HUB_PAGE}:${providerAccount.provider}:${providerAccount.provider_account}`} />
      <StatusPill size="sm" label={KIND_LABELS[providerAccount.kind]} />
      {signInRefused && <StatusPill size="sm" tone="error" label={SIGN_IN_REFUSED} data-testid="hub-provider-account-sign-in-refused" />}
      {!providerAccount.leasable && <StatusPill size="sm" label={NEVER_LENT} />}
      {providerAccount.lend_only && <StatusPill size="sm" label={LEND_ONLY} title={LEND_ONLY_DETAIL} data-testid="hub-provider-account-lend-only" />}
    </>
  )
  const nodeReadings = providerAccount.readings.length > 0 || providerAccount.nodes.length > 0
  const freshest = freshestReading(providerAccount)
  const meta = (
    <>
      <span>{usedBy(on, providerAccount.nodes.map(label))}</span>
      {refusal && <span className="basis-full">{refusal}</span>}
      {providerAccount.base_url && <span className="break-all" data-testid="hub-provider-account-base-url">· {sendsTo(providerAccount.base_url)}</span>}
      {providerAccount.leasable && isCopilot(providerAccount.provider) && <span className="basis-full" data-testid="hub-provider-account-revoke-note">{COPILOT_REVOKE_NOTE}</span>}
    </>
  )
  const focus = useQuotaFocusAccount(providerAccount.provider, providerAccount.provider_account)
  const [managed, setManaged] = useState(false)
  const manage = (providerAccount.leasable || providerAccount.nodes.length > 0 || managed || hubSide?.changeable) && (
    <ManageNodes
      resource={{ kind: "provider_account", provider: providerAccount.provider, provider_account: providerAccount.provider_account, keyless: providerAccount.kind === "keyless" }}
      name={`${providerAccount.provider_name} · ${providerAccount.provider_account}`}
      lendable={providerAccount.leasable}
      unlendable={refusal}
      hub={hubSide && { ...hubSide, ...HUB_PROVIDER_ACCOUNT_WORDS }}
      sharingWarning={providerAccount.sharing_warning}
      onChanged={onChanged}
      onOpened={() => setManaged(true)}
    />
  )
  const signInAgain = providerAccount.kind === "subscription" && <SignInAgainDialog account={{ node: SELF_NODE, provider: providerAccount.provider, account: providerAccount.provider_account }} prominent={signInRefused} onSigned={onSigned} />
  return (
    <ListCard icon={KeyRoundIcon} title={providerAccount.provider_account} pills={<>{pills}<ResourceActions>{signInAgain}{manage}</ResourceActions></>} meta={meta} data-testid="hub-provider-account" className={cn(focus.focused && FOCUSED_RING)} {...focus.attributes}>
      {focus.note && <div className="mt-2">{focus.note}</div>}
      {(providerAccount.hub_reading || nodeReadings) && (
        <div className="mt-3 flex flex-col gap-3">
          {providerAccount.hub_reading && <HubOwnReading reading={providerAccount.hub_reading} freshest={freshest?.reader === "hub"} providerAccount={providerAccount.provider_account} thresholds={providerAccount} limiting={focus.window} />}
          {freshest?.reader === "node" && <ReadingLines reading={freshest.reading} label={label(freshest.reading.node)} providerAccount={providerAccount.provider_account} thresholds={providerAccount} limiting={focus.window} />}
          {nodeReadings && freshest === null && <p className="text-xs text-muted-foreground">{NO_READING}</p>}
        </div>
      )}
      <ItemAccess part="provider_account" item={`${providerAccount.provider}:${providerAccount.provider_account}`} />
    </ListCard>
  )
}

function FleetEndpointCard({ endpoint, label, hubSide, onChanged }: { endpoint: FleetHubEndpoint; label: (node: string) => string; hubSide?: HubSide & { current: string | null }; onChanged: () => void }) {
  const pills = (
    <>
      <StatusPill size="sm" label={ENDPOINT_CLASS_LABELS[endpoint.class]} />
      {endpoint.lendable && !endpoint.keyed && <StatusPill size="sm" label={KEY_LABELS.none} />}
      {!endpoint.lendable && <StatusPill size="sm" tone="warn" label={NEVER_LENT} />}
    </>
  )
  const meta = (
    <>
      <span className="font-mono break-all">{endpoint.model}</span>
      <span data-testid={hubSide?.on ? "hub-model-used-here" : undefined}>{usedBy(hubSide?.on ?? null, endpoint.nodes.map(label))}</span>
      {endpoint.reason && <span className="basis-full">{endpoint.reason}</span>}
      {endpoint.base_url && <span className="break-all" data-testid="hub-model-base-url">· {sendsTo(endpoint.base_url)}</span>}
    </>
  )
  const [managed, setManaged] = useState(false)
  const manage = (endpoint.lendable || endpoint.nodes.length > 0 || managed || hubSide !== undefined) && (
    <ManageNodes
      resource={{ kind: "endpoint", class: endpoint.class, name: endpoint.name, keyless: !endpoint.keyed }}
      name={endpoint.name}
      lendable={endpoint.lendable}
      unlendable={endpoint.lendable ? undefined : (endpoint.reason ?? undefined)}
      hub={hubSide && { ...hubSide, ...hubModelWords(endpoint.class, hubSide.current) }}
      onChanged={onChanged}
      onOpened={() => setManaged(true)}
    />
  )
  return <ListCard icon={ENDPOINT_ICONS[endpoint.class]} title={endpoint.name} pills={<>{pills}<ResourceActions>{manage}</ResourceActions></>} meta={meta} data-testid="hub-model" data-endpoint={`${endpoint.class}/${endpoint.name}`}><ItemAccess part={{ model: endpoint.class === "decisions" ? "decision" : "embedding" }} item={`${endpoint.name}/${endpoint.model}`} /></ListCard>
}

/** The decision and embedding models this server defines, which nodes it lends each to, and why it keeps any to itself. */
function FleetModels({ label }: { label: (node: string) => string }) {
  const { endpoints, failure, reload } = useFleetHubModels()
  const own = useHubOwnModels(reload)
  return (
    <section aria-label={HUB_MODELS} className="flex flex-col gap-2" data-testid="hub-models">
      <h2 className="font-medium">{HUB_MODELS}</h2>
      <p className="text-sm text-muted-foreground">
        {`${HUB_MODELS_DETAIL} `}
        <Link to="/nodes/$node/models" params={{ node: SELF_NODE }} className="text-primary underline-offset-2 hover:underline" data-testid="hub-models-own">{OWN_MODELS}</Link>
        .
      </p>
      {failure && <Notice tone="danger" role="alert" data-testid="hub-models-failed">{failure}</Notice>}
      {own.failure && <Notice tone="danger" role="alert" data-testid="hub-own-models-failed">{hubOwnModelsFailed(own.failure)}</Notice>}
      {endpoints === null && !failure && <p role="status" className="text-sm text-muted-foreground">{LOADING_HUB_MODELS}</p>}
      {endpoints?.length === 0 && <EmptyState icon={ScaleIcon}>{NO_HUB_MODELS}</EmptyState>}
      {endpoints && endpoints.length > 0 && (
        <ul className="flex flex-col gap-2">
          {endpoints.map((endpoint) => <FleetEndpointCard key={`${endpoint.class}/${endpoint.name}`} endpoint={endpoint} label={label} hubSide={own.hubSide(endpoint.class, endpoint.name)} onChanged={reload} />)}
        </ul>
      )}
    </section>
  )
}

/** The hub's providers: every account it stores under each, which nodes borrow each, the newest reading of its quota
 * by the hub or a node, and the custom providers it defines. */
export function HubProvidersPage() {
  const [added, setAdded] = useState<string | null>(null)
  const { providerAccounts, failure, refreshFailure, refresh, reload, busy } = useFleetHubProviderAccounts()
  const own = useHubOwnProviderAccounts(reload)
  const { reload: reloadOwn } = own
  const reloadBoth = useCallback(() => {
    reload()
    reloadOwn()
  }, [reload, reloadOwn])
  const refreshBoth = useCallback(() => {
    void refresh()
    reloadOwn()
  }, [refresh, reloadOwn])
  const label = useNodeLabel()
  const providers = new Map(providerAccounts?.map((providerAccount) => [providerAccount.provider, providerAccount.provider_name]))
  const find = (provider: string, account: string): QuotaFound | null => {
    if (providerAccounts === null) return failure ? "unread" : null
    if (!providers.has(provider)) return "missing"
    return providerAccounts.some((listed) => listed.provider === provider && listed.provider_account === account) ? "account" : "provider"
  }
  return (
    <>
      <PageHeader
        title={PROVIDERS}
        topic="hub-provider-accounts"
        description={HUB_PROVIDERS_DETAIL}
        actions={
          <>
            <RefreshButton busy={busy} refresh={refreshBoth} testId="hub-provider-accounts-refresh" />
            <AddProviderDialog onAdded={(slug) => { setAdded(slug); reloadBoth() }} />
            <HubLoginDialog onSigned={reloadBoth} />
          </>
        }
      />
      <QuotaFocusScope scope={HUB_PAGE} find={find} refresh={refreshBoth}>
        {refreshFailure && <Notice tone="danger" role="alert" data-testid="hub-provider-accounts-refresh-failed">{refreshFailure}</Notice>}
        {failure && <Notice tone="danger" role="alert" data-testid="hub-provider-accounts-failed">{failure}</Notice>}
        {own.failure && <Notice tone="danger" role="alert" data-testid="hub-own-provider-accounts-failed">{hubOwnProviderAccountsFailed(own.failure)}</Notice>}
        {providerAccounts === null && !failure && <p role="status" className="text-muted-foreground">{LOADING_HUB_PROVIDER_ACCOUNTS}</p>}
        {providerAccounts?.length === 0 && <EmptyState icon={KeyRoundIcon}>{NO_HUB_PROVIDER_ACCOUNTS}</EmptyState>}
        {[...providers].map(([provider, name]) => (
          <HubProviderGroup key={provider} provider={provider} name={name}>
            {providerAccounts?.filter((providerAccount) => providerAccount.provider === provider).map((providerAccount) => <FleetProviderAccountCard key={`${providerAccount.kind}:${providerAccount.provider_account}`} providerAccount={providerAccount} label={label} ownKnown={own.own !== null} hubSide={providerAccount.kind === "keyless" ? undefined : own.hubSide(providerAccount.provider, providerAccount.provider_account)} onChanged={reload} onSigned={refreshBoth} />)}
          </HubProviderGroup>
        ))}
        <Suspense fallback={null}>
          <HubCustomProviders key={added} added={added} changed={() => { setAdded(null); reloadBoth() }} usage={{ providerAccounts, own: own.own }} />
        </Suspense>
        <FleetModels label={label} />
      </QuotaFocusScope>
    </>
  )
}

/** One provider's accounts on the hub's Providers page. */
function HubProviderGroup({ provider, name, children }: { provider: string; name: string; children: ReactNode }) {
  const focus = useQuotaFocusPool(provider)
  return (
    <section aria-label={name} className={cn("flex flex-col gap-2 rounded-lg", focus.focused && FOCUSED_RING)} {...focus.attributes}>
      <h2 className="flex flex-wrap items-center gap-2 font-medium">{name}<AttentionMark path={`pool:${HUB_PAGE}:${provider}`} /></h2>
      <h3 className="text-sm text-muted-foreground">{ACCOUNTS}</h3>
      {focus.note}
      <ul className="flex flex-col gap-2">{children}</ul>
    </section>
  )
}
