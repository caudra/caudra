import { useId } from "react"

import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Card, CardAction, CardContent, CardDescription, CardHeader, CardTitle } from "#web/components/ui/card"
import { Checkbox } from "#web/components/ui/checkbox"
import { Label } from "#web/components/ui/label"
import { HelpButton } from "#web/docs/help-button"
import { RELOAD_ASSIGNMENT, SaveBar } from "#web/hub-provider-accounts/node-assignment"
import { useNodeHubModels } from "@/headless/use-hub-provider-accounts"
import type { HubModelsReply, ListedHubEndpoint, RefusedEndpoint } from "@/hub-provider-accounts/api"
import { ENDPOINT_CLASS_LABELS, endpointRefusedBecause, NEVER_LENT, REFUSED, sendsTo } from "@/hub-provider-accounts/text"
import type { NodeId } from "@/lib/node"
import { KEY_LABELS, protocolLabel } from "@/models/form"

export const HUB_MODELS_SECTION = "Hub models"
export const HUB_MODELS_DETAIL = "Decision and embedding models this server lends the node. The node keeps each one and its key in memory only while this server manages it, and sends only to the address shown. Once the node lists a model you lend here, the page offers it above."
export const NO_MODELS_TO_LEND = "This server has no decision or embedding models to lend. Add one on its own Models tab."
export const LOADING_HUB_MODELS = "Loading hub models…"
export const MODELS_NOT_MANAGED = "This server does not manage the node, so it lends it no models. Run caudra link manage on the node to hand it to this one."
export const MODELS_NOT_PAIRED = "Only a node paired with this server can borrow its models."
export const LENT_WITHOUT_KEY = "Lent without its key. Lend the key too?"
export const LEND_THE_KEY = "Lend the key"
export const KEY_ON_SAVE = "The key goes with it once you save."

const refusalOf = (refused: readonly RefusedEndpoint[], endpoint: ListedHubEndpoint) => refused.find((refusal) => refusal.class === endpoint.class && refusal.name === endpoint.name)

/** The hub's endpoints `reply` lends the node, each as `class/name`, but for those the node refused. */
const lentBy = (reply: HubModelsReply) => new Set(reply.endpoints.filter((endpoint) => endpoint.assigned && !refusalOf(reply.refused ?? [], endpoint)).map((endpoint) => `${endpoint.class}/${endpoint.name}`))

/** Which of the hub's own decision and embedding endpoints a paired node may use. `onLent` hears what a save lends,
 * each as `class/name`. */
export function NodeHubModels({ node, onLent }: { node: NodeId; onLent?: (lent: ReadonlySet<string>) => void }) {
  const form = useNodeHubModels(node, onLent && ((reply) => onLent(lentBy(reply))))
  const { view } = form
  if (view.state === "loading") return <p role="status" className="text-sm text-muted-foreground">{LOADING_HUB_MODELS}</p>
  if (view.state === "unpaired") return <p className="text-sm text-muted-foreground" data-testid="node-hub-models-unpaired">{MODELS_NOT_PAIRED}</p>
  if (view.state === "failed") {
    return (
      <Notice tone="danger" data-testid="node-hub-models-failed" action={<Button size="sm" variant="outline" onClick={form.reload}>{RELOAD_ASSIGNMENT}</Button>}>
        {view.message}
      </Notice>
    )
  }
  const { endpoints, managed, refused = [] } = view.reply
  return (
    <section aria-label={HUB_MODELS_SECTION} className="flex flex-col gap-3" data-testid="node-hub-models">
      <Card size="sm">
        <CardHeader className="border-b">
          <CardTitle>{HUB_MODELS_SECTION}</CardTitle>
          <CardDescription>{HUB_MODELS_DETAIL}</CardDescription>
          <CardAction>
            <HelpButton topic="hub-models" label={HUB_MODELS_SECTION} className="pointer-coarse:size-11" />
          </CardAction>
        </CardHeader>
        <CardContent className="flex flex-col gap-3 text-sm">
          {!managed && <p className="text-muted-foreground" data-testid="node-hub-models-unmanaged">{MODELS_NOT_MANAGED}</p>}
          {endpoints.length === 0 && <p className="text-muted-foreground">{NO_MODELS_TO_LEND}</p>}
          {endpoints.length > 0 && (
            <ul className="flex flex-col divide-y">
              {endpoints.map((endpoint) => (
                <EndpointRow
                  key={`${endpoint.class}/${endpoint.name}`}
                  endpoint={endpoint}
                  refusal={refusalOf(refused, endpoint)}
                  chosen={form.chosen(endpoint)}
                  offered={managed && endpoint.lendable}
                  toggle={(on) => form.toggle(endpoint, on)}
                  keyChosen={form.keyChosen(endpoint)}
                  lendKey={() => form.lendKey(endpoint)}
                />
              ))}
            </ul>
          )}
        </CardContent>
      </Card>
      <SaveBar form={form} lent="hub-models" />
    </section>
  )
}

/** One of the hub's endpoints: a box to lend it, what it calls, and why the hub keeps it or the node refused it. */
function EndpointRow({ endpoint, refusal, chosen, offered, toggle, keyChosen, lendKey }: { endpoint: ListedHubEndpoint; refusal?: RefusedEndpoint; chosen: boolean; offered: boolean; toggle: (on: boolean) => void; keyChosen: boolean; lendKey: () => void }) {
  const id = useId()
  const keyWithheld = chosen && offered && endpoint.assigned && endpoint.assigned_keyless === true && endpoint.keyed
  return (
    <li className="flex items-start gap-3 py-3 first:pt-0 last:pb-0" data-testid="node-hub-model" data-endpoint={`${endpoint.class}/${endpoint.name}`}>
      <Checkbox id={id} checked={chosen} disabled={!chosen && !offered} onCheckedChange={(checked) => toggle(checked === true)} className="mt-0.5 pointer-coarse:mt-0" />
      <div className="flex min-w-0 flex-1 flex-col gap-1">
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
          <Label htmlFor={id} className="font-medium break-words">{endpoint.name}</Label>
          <StatusPill size="sm" label={ENDPOINT_CLASS_LABELS[endpoint.class]} />
          {endpoint.lendable && !endpoint.keyed && <StatusPill size="sm" label={KEY_LABELS.none} />}
          {!endpoint.lendable && <StatusPill size="sm" tone="warn" label={NEVER_LENT} />}
          {refusal && <StatusPill size="sm" tone="warn" label={REFUSED} />}
        </div>
        {endpoint.model !== "" && (
          <p className="text-xs break-all text-muted-foreground">
            <span className="font-mono">{endpoint.model}</span>
            {endpoint.protocol !== "" && ` · ${protocolLabel(endpoint.protocol)}`}
          </p>
        )}
        {endpoint.base_url && <p className="text-xs break-all text-muted-foreground" data-testid="node-hub-model-base-url">{sendsTo(endpoint.base_url)}</p>}
        {endpoint.reason && <p className="text-xs text-muted-foreground" data-testid="node-hub-model-unlendable">{endpoint.reason}</p>}
        {keyWithheld && !keyChosen && (
          <Notice tone="info" data-testid="node-hub-model-keyless" action={<Button size="sm" variant="outline" onClick={lendKey}>{LEND_THE_KEY}</Button>}>
            {LENT_WITHOUT_KEY}
          </Notice>
        )}
        {keyWithheld && keyChosen && <p className="text-xs text-muted-foreground" data-testid="node-hub-model-key-chosen">{KEY_ON_SAVE}</p>}
        {refusal && <Notice tone="warning" data-testid="node-hub-model-refused">{endpointRefusedBecause(endpoint.name, refusal.code)}</Notice>}
      </div>
    </li>
  )
}
