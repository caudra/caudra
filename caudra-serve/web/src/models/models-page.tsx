import { useId, useState } from "react"
import { Link } from "@tanstack/react-router"
import { ActivityIcon, BinaryIcon, PencilIcon, PowerIcon, PowerOffIcon, ScaleIcon, TextCursorInputIcon, Trash2Icon, type LucideIcon } from "lucide-react"

import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard, RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { RefreshButton, ResourceHeader } from "#web/components/surfaces/panel-header"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { HelpButton } from "#web/docs/help-button"
import { AddEndpointDialog, CLASS_HELP, EditEndpointDialog } from "#web/models/endpoint-dialog"
import { ImageModelSection } from "#web/models/image-model"
import { RENAME, RenameEndpointDialog } from "#web/models/rename-endpoint-dialog"
import { TestLine, TESTING } from "#web/models/test-line"
import { NodeHubModels } from "#web/hub-provider-accounts/node-models"
import { useImageModels } from "@/headless/use-image-models"
import { testKey, useNodeModels, type NodeModels } from "@/headless/use-models"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { MODEL_CLASSES, type ClassReply, type Endpoint, type ModelClass } from "@/models/api"
import { CHOSEN_BUT_OFF, CLASS_DETAILS, CLASS_EMPTY, CLASS_TITLES, FROM_HUB, hostOf, IN_USE, isChosen, keepLabel, KEY_LABELS, LAPSED_NOTICES, LENT_OFFERS, lentOffers, lentUseLabel, MODELS_DETAIL, OFF, protocolLabel, switchOffer, type FormTarget } from "@/models/form"

export const LOADING_MODELS = "Loading models…"
export const MODELS_UNSUPPORTED = "This node runs a Caudra that does not serve its models to this page. Update it to manage them here."
export const NEEDS_FIX = "Needs a fix"
export const TEST = "Test"
export const EDIT = "Edit"
export const USE = "Use this one"
export const STOP_USING = "Stop using"
export const REMOVE = "Remove"
export const removeTitle = (name: string) => `Remove ${name}?`
export const REMOVE_DETAIL = "The node deletes its table from providers.toml and its saved key. When it is in use, the node uses none of this kind."
export const dimensionsOf = (width: number) => `${width} dimensions`
export const actionsFor = (name: string) => `${name} actions`
export const DECISION_SETTINGS_LEAD = "Its thresholds and features are in"
export const DECISION_SETTINGS = "Decisions settings"
const DECISIONS_SECTION = "decisions"
const OFF_VALUE = ":off"
const CLASS_ICONS: Record<ModelClass, LucideIcon> = { decisions: ScaleIcon, embeddings: BinaryIcon }

/** Picks the endpoint of a class the node uses, or none. */
function ActivePicker({ kind, reply, models }: { kind: ModelClass; reply: ClassReply; models: NodeModels }) {
  const id = useId()
  const chosen = reply.endpoints.findIndex((endpoint) => isChosen(reply, endpoint))
  const pick = (value: string) => {
    const endpoint = value === OFF_VALUE ? undefined : reply.endpoints[Number(value)]
    void models.activate(kind, endpoint === undefined ? null : { name: endpoint.name, source: endpoint.source })
  }
  return (
    <div className="flex items-center gap-2 text-sm">
      <span id={id} className="text-muted-foreground">{IN_USE}</span>
      <Select value={chosen < 0 ? OFF_VALUE : String(chosen)} disabled={models.busy || !models.canWrite} onValueChange={pick}>
        <SelectTrigger aria-labelledby={id} size="sm" className="min-w-32 pointer-coarse:min-h-11" data-testid={`models-active-${kind}`}>
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          <SelectItem value={OFF_VALUE}>{OFF}</SelectItem>
          {reply.endpoints.map((endpoint, index) => <SelectItem key={`${endpoint.source}/${endpoint.name}`} value={String(index)}>{endpoint.name}</SelectItem>)}
        </SelectContent>
      </Select>
    </div>
  )
}

function EndpointCard({ kind, reply, endpoint, models, edit, rename, remove }: { kind: ModelClass; reply: ClassReply; endpoint: Endpoint; models: NodeModels; edit: () => void; rename: () => void; remove: () => void }) {
  const chosen = isChosen(reply, endpoint)
  const active = chosen && reply.lapsed === undefined
  const test = models.tests[testKey(kind, endpoint.name)]
  const preset = reply.presets.find((shown) => shown.name === endpoint.preset)
  const own = endpoint.source === "own"
  const runTest = () => void models.testSaved(kind, endpoint.name)
  const toggleUse: RowAction = chosen
    ? { label: STOP_USING, icon: PowerOffIcon, onSelect: () => void models.activate(kind, null), disabled: models.busy, testId: "model-stop" }
    : { label: USE, icon: PowerIcon, onSelect: () => void models.activate(kind, { name: endpoint.name, source: endpoint.source }), disabled: models.busy, testId: "model-use" }
  const actions: RowAction[] = [
    ...(models.canTest ? [{ label: TEST, icon: ActivityIcon, onSelect: runTest, disabled: test?.state === "testing", testId: "model-test-menu" }] : []),
    ...(!models.canWrite
      ? []
      : own
        ? [
            { label: EDIT, icon: PencilIcon, onSelect: edit, movesFocus: true, testId: "model-edit" },
            { label: RENAME, icon: TextCursorInputIcon, onSelect: rename, disabled: models.busy, movesFocus: true, testId: "model-rename" },
            toggleUse,
            { label: REMOVE, icon: Trash2Icon, onSelect: remove, destructive: true, movesFocus: true, testId: "model-remove" },
          ]
        : [toggleUse]),
  ]
  const pills = (
    <>
      <StatusPill size="sm" label={preset?.label ?? protocolLabel(endpoint.protocol)} />
      {active && <StatusPill size="sm" tone="ok" label={IN_USE} data-testid="model-in-use" />}
      {chosen && !active && <StatusPill size="sm" tone="warn" label={CHOSEN_BUT_OFF} data-testid="model-chosen-off" />}
      {!own && <StatusPill size="sm" label={FROM_HUB} data-testid="model-from-hub" />}
      {endpoint.problem !== null && <StatusPill size="sm" tone="warn" label={NEEDS_FIX} />}
    </>
  )
  const meta = (
    <>
      <span className="font-mono break-all">{endpoint.model}</span>
      {endpoint.base_url !== null && <span className="break-all">· {hostOf(endpoint.base_url)}</span>}
      {endpoint.dimensions !== null && <span>· {dimensionsOf(endpoint.dimensions)}</span>}
      <span data-testid="model-key-state">· {KEY_LABELS[endpoint.key]}</span>
    </>
  )
  return (
    <ListCard
      icon={CLASS_ICONS[kind]}
      title={endpoint.name}
      pills={pills}
      meta={meta}
      aside={models.canTest && (
        <Button size="sm" variant="outline" className="pointer-coarse:min-h-11 max-sm:hidden" disabled={test?.state === "testing"} title={test?.state === "testing" ? TESTING : undefined} onClick={runTest} data-testid="model-test-saved">
          {TEST}
        </Button>
      )}
      menu={actions.length > 0 && <RowMenu label={actionsFor(endpoint.name)} actions={actions} testId="model-menu" />}
      data-testid="model-endpoint"
      data-endpoint={endpoint.name}
    >
      {endpoint.problem !== null && <p className="mt-1 text-xs text-amber-700 dark:text-amber-400">{endpoint.problem}</p>}
      {test && <div className="mt-1.5"><TestLine test={test} /></div>}
    </ListCard>
  )
}

/** What the hub lends that the class could use: each usable model while none is chosen, and a switch to each one a
 * lend from this page just brought while another is in use. */
function LentOffers({ kind, reply, models }: { kind: ModelClass; reply: ClassReply; models: NodeModels }) {
  const offered = lentOffers(reply)
  const use = (name: string) => void models.activate(kind, { name, source: "hub" })
  return (
    <>
      {offered.length > 0 && (
        <Notice
          tone="info"
          role="status"
          action={offered.map((endpoint) => (
            <Button key={endpoint.name} size="sm" variant="outline" disabled={models.busy} onClick={() => use(endpoint.name)} className="pointer-coarse:min-h-11" data-testid="models-use-lent">
              {lentUseLabel(endpoint.name)}
            </Button>
          ))}
          data-testid={`models-lent-${kind}`}
        >
          {LENT_OFFERS[kind]}
        </Notice>
      )}
      {models.switchOffers.filter((offer) => offer.kind === kind).map((offer) => (
        <Notice
          key={offer.name}
          tone="info"
          role="status"
          action={
            <>
              <Button size="sm" disabled={models.busy} onClick={() => { models.dismiss(kind, offer.name); use(offer.name) }} className="pointer-coarse:min-h-11" data-testid="models-switch-use">{lentUseLabel(offer.name)}</Button>
              <Button size="sm" variant="outline" onClick={() => models.dismiss(kind, offer.name)} className="pointer-coarse:min-h-11" data-testid="models-switch-keep">{keepLabel(offer.current)}</Button>
            </>
          }
          data-testid={`models-switch-${kind}`}
        >
          {switchOffer(offer.current, offer.name)}
        </Notice>
      ))}
    </>
  )
}

/** One class of endpoints: which one is in use, a card for each, and a way to add another. */
function ClassSection({ node, kind, reply, models }: { node: NodeId; kind: ModelClass; reply: ClassReply; models: NodeModels }) {
  const heading = useId()
  const [editing, setEditing] = useState<Extract<FormTarget, { kind: "edit" }> | null>(null)
  const [removing, setRemoving] = useState<string | null>(null)
  const [renaming, setRenaming] = useState<string | null>(null)
  return (
    <section aria-labelledby={heading} className="flex flex-col gap-2" data-testid={`models-${kind}`}>
      <Sticky className="-mx-4 -my-1 flex flex-wrap items-center gap-x-2 gap-y-1 px-4 py-1" data-testid={`models-${kind}-header`}>
        <div className="flex items-center gap-1">
          <h2 id={heading} className="font-medium">{CLASS_TITLES[kind]}</h2>
          <HelpButton topic={CLASS_HELP[kind]} label={CLASS_TITLES[kind]} className="pointer-coarse:size-11" />
        </div>
        <div className="ml-auto flex flex-wrap items-center gap-2">
          {reply.endpoints.length > 0 && <ActivePicker kind={kind} reply={reply} models={models} />}
          {models.canWrite && <AddEndpointDialog kind={kind} reply={reply} models={models} />}
        </div>
      </Sticky>
      <p className="text-sm text-muted-foreground">
        {CLASS_DETAILS[kind]}
        {kind === "decisions" && (
          <>
            {` ${DECISION_SETTINGS_LEAD} `}
            <Link to="/nodes/$node/settings/$section" params={{ node, section: DECISIONS_SECTION }} className="text-primary underline-offset-2 hover:underline" data-testid="models-decision-settings">{DECISION_SETTINGS}</Link>
            .
          </>
        )}
      </p>
      {reply.lapsed && <Notice tone="warning" role="status" data-testid={`models-lapsed-${kind}`}>{LAPSED_NOTICES[reply.lapsed.reason](reply.lapsed.name)}</Notice>}
      {models.canWrite && <LentOffers kind={kind} reply={reply} models={models} />}
      {reply.endpoints.length === 0 ? (
        <EmptyState icon={CLASS_ICONS[kind]} data-testid={`models-empty-${kind}`}>{CLASS_EMPTY[kind]}</EmptyState>
      ) : (
        <ul className="flex flex-col gap-2">
          {reply.endpoints.map((endpoint) => (
            <EndpointCard key={endpoint.name} kind={kind} reply={reply} endpoint={endpoint} models={models} edit={() => setEditing({ kind: "edit", endpoint })} rename={() => setRenaming(endpoint.name)} remove={() => setRemoving(endpoint.name)} />
          ))}
        </ul>
      )}
      <EditEndpointDialog kind={kind} reply={reply} target={editing} models={models} close={() => setEditing(null)} />
      {renaming !== null && <RenameEndpointDialog kind={kind} reply={reply} from={renaming} models={models} close={() => setRenaming(null)} />}
      <ConfirmAction
        open={removing !== null}
        onOpenChange={(open) => { if (!open) setRemoving(null) }}
        title={removeTitle(removing ?? "")}
        detail={REMOVE_DETAIL}
        confirm={REMOVE}
        onConfirm={() => { if (removing !== null) void models.remove(kind, removing) }}
        testId="model-remove-confirm"
      />
    </section>
  )
}

/** A node's decision, embedding, and image models, which this hub manages. */
export function ModelsPage({ node }: { node: NodeId }) {
  const models = useNodeModels(node)
  const images = useImageModels(node, models.canReadImages)
  const { view } = models
  const refresh = () => {
    models.reread()
    images.reread()
  }
  return (
    <section aria-label="Models" className="flex flex-col gap-6" data-testid="node-models">
      <ResourceHeader description={MODELS_DETAIL}>
        <RefreshButton refresh={refresh} busy={models.busy || view.state === "loading"} testId="models-refresh" />
      </ResourceHeader>
      {view.state === "ready" && !models.canWrite && <Notice tone="info" data-testid="models-read-only">This node allows viewing model endpoints but not changing them.</Notice>}
      {models.notice && <Notice tone="info" role="status" data-testid="models-notice">{models.notice}</Notice>}
      {models.failure && <Notice tone="danger" role="alert" data-testid="models-failed">{models.failure}</Notice>}
      {view.state === "loading" && <p role="status" className="text-muted-foreground">{LOADING_MODELS}</p>}
      {view.state === "unsupported" && <Notice tone="info" data-testid="models-unsupported">{MODELS_UNSUPPORTED}</Notice>}
      {view.state === "failed" && <Notice tone="danger" role="alert" data-testid="models-unreadable">{view.message}</Notice>}
      {view.state === "ready" && MODEL_CLASSES.map((kind) => <ClassSection key={kind} node={node} kind={kind} reply={view.reply[kind]} models={models} />)}
      {models.canReadImages && <ImageModelSection images={images} canPick={models.canPickImages} />}
      {view.state === "ready" && node !== SELF_NODE && <NodeHubModels node={node} onLent={models.awaitLent} />}
    </section>
  )
}
