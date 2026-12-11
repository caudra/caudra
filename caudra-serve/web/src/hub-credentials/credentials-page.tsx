import { lazy, Suspense, useCallback, useEffect, useRef, useState, type ReactNode } from "react"
import { Link } from "@tanstack/react-router"
import { BinaryIcon, KeyRoundIcon, LoaderCircleIcon, MonitorIcon, RefreshCwIcon, ScaleIcon, ServerIcon, type LucideIcon } from "lucide-react"
import { cn } from "cn"

import { QuotaWindowRow } from "#web/credentials/quota-bar"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { PageHeader } from "#web/fleet/layout"
import { HubLoginDialog } from "#web/hub-credentials/login-dialog"
import type { ManagedResource } from "#web/hub-credentials/manage-nodes"
import { AddProviderDialog } from "#web/hub-credentials/provider-dialog"
import { LEND_ONLY, LEND_ONLY_DETAIL, type Thresholds } from "@/credentials/usage"
import { useFleetHubCredentials, useFleetHubModels, useHubOwnCredentials, useHubOwnModels } from "@/headless/use-hub-credentials"
import type { HubSide } from "@/headless/use-hub-assignments"
import type { FleetHubCredential, FleetHubEndpoint, HubReading, QuotaReading } from "@/hub-credentials/api"
import { COPILOT_REVOKE_NOTE, ENDPOINT_CLASS_LABELS, HUB_CREDENTIAL_WORDS, HUB_CREDENTIALS, HUB_READER, HUB_READING_STATES, hubModelWords, hubOwnCredentialsFailed, hubOwnModelsFailed, isCopilot, KIND_LABELS, NEVER_LENT, NO_READING, noteText, providerName, READING_NOW, readingAgeOf, resetsAt, sendsTo, STALE, STALE_DETAIL, unlendableDetail, usedBy } from "@/hub-credentials/text"
import { SELF_NODE, shortNodeId } from "@/lib/node"
import type { ModelClass } from "@/models/api"
import { KEY_LABELS } from "@/models/form"
import { listedNodes, useApp } from "@/store"

export const HUB_CREDENTIALS_DETAIL =
  "Choose which nodes can borrow each credential under Manage nodes or on the node's Credentials page. The hub and each node report quota separately."
export const NO_HUB_CREDENTIALS = "No credentials yet. Sign in to a provider to add one."
export const LOADING_HUB_CREDENTIALS = "Loading credentials…"
export const HUB_MODELS = "Decision and embedding models"
export const HUB_MODELS_DETAIL = "Models this server defines, which it can lend with their keys to a node it manages. Choose which nodes may use one with Manage nodes, or on a node's Models tab. Add or change them on"
export const OWN_MODELS = "this server's Models tab"
export const NO_HUB_MODELS = "This server has no decision or embedding models yet. Add one on its Models tab to lend it."
const LOADING_HUB_MODELS = "Loading models…"
const REFRESH = "Refresh"
export const MANAGE_NODES = "Manage nodes…"
const ManageNodesDialog = lazy(() => import("#web/hub-credentials/manage-nodes").then((module) => ({ default: module.ManageNodesDialog })))
const ProvidersPage = lazy(() => import("#web/providers/providers-page").then((module) => ({ default: module.ProvidersPage })))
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

/** Opens the Manage nodes dialog, loaded the first time it opens and kept so closing it returns focus here. `onOpened`
 * hears it open, so a card keeps it after a save takes the last node off a resource this server cannot lend. */
export function ManageNodes({ onOpened, ...managed }: ManagedResource & { onOpened: () => void }) {
  const [open, setOpen] = useState(false)
  const [loaded, setLoaded] = useState(false)
  const opener = useRef<HTMLButtonElement>(null)
  return (
    <>
      <Button ref={opener} size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => { setLoaded(true); setOpen(true); onOpened() }} data-testid="manage-nodes">{MANAGE_NODES}</Button>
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

function Windows({ credential, windows, thresholds }: { credential: string; windows: QuotaReading["windows"]; thresholds: Thresholds }) {
  return windows.map((window) => <QuotaWindowRow key={window.label} credential={credential} label={window.label} used={window.used_percent} resetsAt={resetsAt(window)} thresholds={thresholds} />)
}

/** One node's latest reading of a credential's quota, under the node's `label`. */
export function ReadingLines({ reading, label, credential, thresholds }: { reading: QuotaReading; label: string; credential: string; thresholds: Thresholds }) {
  return (
    <Reading icon={MonitorIcon} reader={label} age={readingAgeOf(reading)} data-testid="hub-credential-reading">
      <Windows credential={credential} windows={reading.windows} thresholds={thresholds} />
    </Reading>
  )
}

/** What this server read itself of a subscription it stores. */
function HubOwnReading({ reading, credential, thresholds }: { reading: HubReading; credential: string; thresholds: Thresholds }) {
  const read = reading.state === "read" ? reading : null
  return (
    <Reading icon={ServerIcon} reader={HUB_READER} age={read ? readingAgeOf(read) : undefined} stale={read?.stale} data-testid="hub-own-reading">
      {reading.reading && (
        <p role="status" className="flex items-center gap-1.5 text-xs text-muted-foreground">
          <LoaderCircleIcon aria-hidden className="size-3.5 animate-spin motion-reduce:animate-none" />
          {READING_NOW}
        </p>
      )}
      {read && <Windows credential={credential} windows={read.windows} thresholds={thresholds} />}
      {read?.notes?.map((note) => <p key={note.label} className="text-xs" data-testid="hub-reading-note">{noteText(note)}</p>)}
      {reading.state === "failed" && <p className="text-xs text-destructive">{reading.reason}</p>}
      {!reading.reading && (reading.state === "not_read" || reading.state === "unsupported") && <p className="text-xs text-muted-foreground">{HUB_READING_STATES[reading.state]}</p>}
    </Reading>
  )
}

function FleetCredentialCard({ credential, label, hubSide, ownKnown, onChanged }: { credential: FleetHubCredential; label: (node: string) => string; hubSide?: HubSide; ownKnown: boolean; onChanged: () => void }) {
  const on = ownKnown ? (hubSide?.on ?? credential.lend_only !== true) : null
  const refusal = credential.leasable ? undefined : unlendableDetail(credential.unlendable)
  const pills = (
    <>
      <StatusPill size="sm" label={KIND_LABELS[credential.kind]} />
      {!credential.leasable && <StatusPill size="sm" label={NEVER_LENT} />}
      {credential.lend_only && <StatusPill size="sm" label={LEND_ONLY} title={LEND_ONLY_DETAIL} data-testid="hub-credential-lend-only" />}
    </>
  )
  const nodeReadings = credential.readings.length > 0 || credential.nodes.length > 0
  const meta = (
    <>
      <span>{usedBy(on, credential.nodes.map(label))}</span>
      {refusal && <span className="basis-full">{refusal}</span>}
      {credential.base_url && <span className="break-all" data-testid="hub-credential-base-url">· {sendsTo(credential.base_url)}</span>}
      {credential.leasable && isCopilot(credential.provider) && <span className="basis-full" data-testid="hub-credential-revoke-note">{COPILOT_REVOKE_NOTE}</span>}
    </>
  )
  const [managed, setManaged] = useState(false)
  const manage = (credential.leasable || credential.nodes.length > 0 || managed || hubSide?.changeable) && (
    <ManageNodes
      resource={{ kind: "provider_account", provider: credential.provider, provider_account: credential.provider_account, keyless: credential.kind === "keyless" }}
      name={`${providerName(credential.provider)} · ${credential.provider_account}`}
      lendable={credential.leasable}
      unlendable={refusal}
      hub={hubSide && { ...hubSide, ...HUB_CREDENTIAL_WORDS }}
      sharingWarning={credential.sharing_warning}
      onChanged={onChanged}
      onOpened={() => setManaged(true)}
    />
  )
  return (
    <ListCard icon={KeyRoundIcon} title={credential.provider_account} pills={pills} meta={meta} aside={manage} data-testid="hub-credential">
      {(credential.hub_reading || nodeReadings) && (
        <div className="mt-3 flex flex-col gap-3">
          {credential.hub_reading && <HubOwnReading reading={credential.hub_reading} credential={credential.provider_account} thresholds={credential} />}
          {credential.readings.map((reading) => <ReadingLines key={reading.node} reading={reading} label={label(reading.node)} credential={credential.provider_account} thresholds={credential} />)}
          {nodeReadings && credential.readings.length === 0 && <p className="text-xs text-muted-foreground">{NO_READING}</p>}
        </div>
      )}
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
  return <ListCard icon={ENDPOINT_ICONS[endpoint.class]} title={endpoint.name} pills={pills} meta={meta} aside={manage} data-testid="hub-model" data-endpoint={`${endpoint.class}/${endpoint.name}`} />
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

/** The hub's vault: every credential it stores, which nodes borrow each, and what the hub and each node read of its quota. */
export function HubCredentialsPage() {
  const [added, setAdded] = useState<string | null>(null)
  const { credentials, failure, refreshFailure, refresh, reload, busy } = useFleetHubCredentials()
  const own = useHubOwnCredentials(reload)
  const { reload: reloadOwn } = own
  const reloadBoth = useCallback(() => {
    reload()
    reloadOwn()
  }, [reload, reloadOwn])
  const label = useNodeLabel()
  const providers = [...new Set(credentials?.map((credential) => credential.provider))]
  return (
    <>
      <PageHeader
        title={HUB_CREDENTIALS}
        topic="hub-credentials"
        description={HUB_CREDENTIALS_DETAIL}
        actions={
          <>
            <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={busy} onClick={() => { void refresh(); reloadOwn() }} title={REFRESH} data-testid="hub-credentials-refresh">
              <RefreshCwIcon className={cn(busy && "animate-spin motion-reduce:animate-none")} />
              <span className="max-sm:sr-only">{REFRESH}</span>
            </Button>
            <AddProviderDialog onAdded={(slug) => { setAdded(slug); reloadBoth() }} />
            <HubLoginDialog onSigned={reloadBoth} />
          </>
        }
      />
      {refreshFailure && <Notice tone="danger" role="alert" data-testid="hub-credentials-refresh-failed">{refreshFailure}</Notice>}
      {failure && <Notice tone="danger" role="alert" data-testid="hub-credentials-failed">{failure}</Notice>}
      {own.failure && <Notice tone="danger" role="alert" data-testid="hub-own-credentials-failed">{hubOwnCredentialsFailed(own.failure)}</Notice>}
      {credentials === null && !failure && <p role="status" className="text-muted-foreground">{LOADING_HUB_CREDENTIALS}</p>}
      {credentials?.length === 0 && <EmptyState icon={KeyRoundIcon}>{NO_HUB_CREDENTIALS}</EmptyState>}
      {providers.map((provider) => (
        <section key={provider} aria-label={providerName(provider)} className="flex flex-col gap-2">
          <h2 className="font-medium">{providerName(provider)}</h2>
          <ul className="flex flex-col gap-2">
            {credentials?.filter((credential) => credential.provider === provider).map((credential) => <FleetCredentialCard key={`${credential.kind}:${credential.provider_account}`} credential={credential} label={label} ownKnown={own.own !== null} hubSide={credential.kind === "keyless" ? undefined : own.hubSide(credential.provider, credential.provider_account)} onChanged={reload} />)}
          </ul>
        </section>
      ))}
      <Suspense fallback={null}>
        <ProvidersPage key={added} node={SELF_NODE} hub={{
          added, changed: () => { setAdded(null); reloadBoth() },
          credentials, own: own.own,
        }} />
      </Suspense>
      <FleetModels label={label} />
    </>
  )
}
