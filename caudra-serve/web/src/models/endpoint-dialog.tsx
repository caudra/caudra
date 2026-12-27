import { useId, useState, type FormEvent, type ReactNode } from "react"
import { ChevronRightIcon, ExternalLinkIcon, PlusIcon, SearchIcon } from "lucide-react"
import { cn } from "cn"

import { Combobox, keepsEscape } from "#web/components/combobox"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader, DialogTrigger } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { DialogHelpTitle, type HelpTopic } from "#web/docs/help-button"
import { TestLine } from "#web/models/test-line"
import { useEndpointModels } from "@/headless/use-endpoint-models"
import type { NodeModels } from "@/headless/use-models"
import type { ClassReply, ModelClass, Preset } from "@/models/api"
import { isWholeReference } from "@/providers/form"
import {
  asksBaseUrl,
  asksDimensions,
  automaticUsageProvider,
  defaultUsageProvider,
  dimensionsFor,
  draftOf,
  fieldsOf,
  hostOf,
  keyNeededForTest,
  matchingPresets,
  modelGroups,
  needsConsent,
  presetOf,
  problemsOf,
  protocolLabel,
  referenceHint,
  STALE_FORM,
  takesKey,
  USAGE_PROVIDER_HINT,
  USAGE_PROVIDER_LABEL,
  type EndpointFields,
  type FormTarget,
  type ListState,
  type TestState,
} from "@/models/form"

export const ADD_MODEL = "Add"
export const ADD_TITLES: Record<ModelClass, string> = { decisions: "Add a decision model", embeddings: "Add an embedding model" }
export const PICK_DETAIL = "Pick a service, or a custom endpoint for another server."
export const SEARCH_PRESETS = "Search services"
export const NO_PRESET_MATCH = "No service matches."
export const CUSTOM_ENDPOINT = "Custom endpoint"
export const CUSTOM_DETAIL = "Another server, at an address you give"
export const NO_KEY_NEEDED = "No key needed"
export const editTitle = (name: string) => `Edit ${name}`
export const FORM_DETAIL = "Test it before you save. The key goes to the node and never comes back to this page."
export const NAME_LABEL = "Name"
export const NAME_HINT = "How lists and commands name it on the node."
export const PROTOCOL_LABEL = "Protocol"
export const BASE_URL_LABEL = "Base URL"
export const BASE_URL_HINT = "The address of its API, without the path Caudra adds to it."
export const MODEL_LABEL = "Model"
export const MODEL_HINT = "The model name the server serves."
export const MODEL_LIST_HINT = "Pick a model the server lists, or type any name."
export const LISTING_MODELS = "Asking the server for its models…"
export const NO_MODELS_LISTED = "The server lists no models for this. Type a name."
export const LIST_AGAIN = "Try again"
export const LISTED_MODELS = "Models the server lists"
export const LISTED_WIDTHS = "Dimensions the model offers"
export const DIMENSIONS_LABEL = "Dimensions"
export const DIMENSIONS_HINT = "The vector width to ask for. Leave empty for the model's own."
export const KEY_LABEL = "API key"
export const GET_KEY = "Get a key"
export const KEY_HINTS = {
  new: "Saved on the node, never shown again.",
  newOrReference: "Saved on the node, never shown again. To read it on the node instead, enter {env:NAME} or {file:PATH}.",
  keyless: "Optional. A server on your own machine often needs none.",
  stored: "Leave empty to keep the saved key.",
  env: "Leave empty to use the key from the node's environment.",
} as const
export const SIGN_IN_LABEL = "Sign-in"
export const SIGN_IN_HINT = "Sends the node's Copilot sign-in, not a key. Sign in on the node with caudra auth login copilot, or copilot-enterprise."
export const KEYLESS_LABEL = "This address takes no key"
export const KEYLESS_DETAIL = "Saving deletes the saved key, and the node then sends none."
export const PLAIN_HTTP_LABEL = "Allow plain HTTP"
export const PLAIN_HTTP_DETAIL = "Text and the key cross the network unencrypted. Allow it only over a network you trust, such as an encrypted tunnel."
export const TEST = "Test"
export const SAVE = "Save"
export const BACK = "Back"
export const RELOAD = "Reload"
const FIELD_CLASS = "pointer-coarse:min-h-11"
/** The select's value for no `usage_provider`, which no provider slug can take. */
const AUTOMATIC = ":automatic"
export const CLASS_HELP: Record<ModelClass, HelpTopic> = { decisions: "decision-endpoints", embeddings: "embedding-endpoints" }

function Field({ id, label, hint, problem, aside, action, children }: { id: string; label: string; hint: string; problem?: string; aside?: ReactNode; action?: ReactNode; children: ReactNode }) {
  return (
    <div className="flex flex-col gap-1 text-sm">
      <div className="flex items-center gap-2">
        <label htmlFor={id} className="font-medium">{label}</label>
        {aside}
      </div>
      {children}
      <div className="flex items-start gap-2">
        <span id={`${id}-hint`} aria-live="polite" className={cn("min-w-0 flex-1 text-xs wrap-anywhere", problem === undefined ? "text-muted-foreground" : "text-destructive")}>{problem ?? hint}</span>
        {action}
      </div>
    </div>
  )
}

/** Every preset of a class, filtered by what the user types, then a custom endpoint. */
function PresetPicker({ presets, choose }: { presets: readonly Preset[]; choose: (preset: Preset | null) => void }) {
  const id = useId()
  const [query, setQuery] = useState("")
  const shown = matchingPresets(presets, query)
  const row = "flex w-full items-center gap-3 rounded-lg px-2 py-2 text-left hover:bg-accent focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11"
  return (
    <div className="flex min-h-0 flex-col gap-2">
      <label htmlFor={`${id}-search`} className="sr-only">{SEARCH_PRESETS}</label>
      <div className="relative">
        <SearchIcon aria-hidden className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
        <Input id={`${id}-search`} type="search" autoComplete="off" spellCheck={false} placeholder={SEARCH_PRESETS} value={query} onChange={(event) => setQuery(event.target.value)} className={`pl-8 ${FIELD_CLASS}`} data-testid="model-preset-search" />
      </div>
      <ul className="-mx-1 flex flex-col px-1" aria-label={SEARCH_PRESETS}>
        {shown.map((preset) => (
          <li key={preset.name}>
            <button type="button" className={row} onClick={() => choose(preset)} data-testid={`model-preset-${preset.name}`}>
              <span className="flex min-w-0 flex-1 flex-col">
                <span className="truncate font-medium">{preset.label}</span>
                <span className="text-xs break-words text-muted-foreground">
                  {hostOf(preset.base_url)} · {preset.model}
                  {preset.keyless && ` · ${NO_KEY_NEEDED}`}
                </span>
              </span>
              <ChevronRightIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
            </button>
          </li>
        ))}
        {shown.length === 0 && <li className="px-2 py-2 text-sm text-muted-foreground" data-testid="model-preset-none">{NO_PRESET_MATCH}</li>}
        <li className="mt-1 border-t pt-1">
          <button type="button" className={row} onClick={() => choose(null)} data-testid="model-preset-custom">
            <span className="flex min-w-0 flex-1 flex-col">
              <span className="font-medium">{CUSTOM_ENDPOINT}</span>
              <span className="text-xs text-muted-foreground">{CUSTOM_DETAIL}</span>
            </span>
            <ChevronRightIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
          </button>
        </li>
      </ul>
    </div>
  )
}

/** What the model field says under it of the list its server gives. */
function listHint(list: ListState | undefined): string {
  switch (list?.state) {
    case "asking": return LISTING_MODELS
    case "failed":
    case "blocked": return list.message
    case "listed": return list.models.length === 0 ? NO_MODELS_LISTED : MODEL_LIST_HINT
    default: return MODEL_LIST_HINT
  }
}

/** The key field's hint. `references` says the node writes a typed reference as one, which an older node saves as the
 * key, so only then does it offer them. */
export function keyHint(target: FormTarget, preset: Preset | null, references: boolean) {
  if (target.kind === "edit" && target.endpoint.api_key_text) return referenceHint(target.endpoint.api_key_text)
  if (target.kind === "edit" && (target.endpoint.key === "stored" || target.endpoint.key === "env")) return KEY_HINTS[target.endpoint.key]
  if (preset?.keyless) return KEY_HINTS.keyless
  return references ? KEY_HINTS.newOrReference : KEY_HINTS.new
}

/** The short form of one endpoint: only the fields its preset leaves open, a test of what it holds, and a save.
 * It saves against the revision it opened with, and after the node refuses that as stale it saves nothing until
 * Reload shows the latest. */
function EndpointForm({ kind, reply, target: opening, models, back, done }: { kind: ModelClass; reply: ClassReply; target: FormTarget; models: NodeModels; back?: () => void; done: () => void }) {
  const id = useId()
  const taken = reply.endpoints.map((endpoint) => endpoint.name)
  const [target, setTarget] = useState(opening)
  const [opened, setOpened] = useState(models.revision)
  const [stale, setStale] = useState(false)
  const [fields, setFields] = useState<EndpointFields>(() => fieldsOf(target, taken, reply.protocols))
  const [checked, setChecked] = useState(false)
  const [askConsent, setAskConsent] = useState(false)
  const [test, setTest] = useState<TestState | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const preset = presetOf(target, reply.presets)
  const problems = problemsOf(fields, target, taken)
  const shown = (problem: string | undefined) => (checked ? problem : undefined)
  const valid = Object.keys(problems).length === 0
  const set = (changed: Partial<EndpointFields>) => {
    setFields((current) => ({ ...current, ...changed }))
    setTest(null)
  }
  const name = fields.name.trim()
  const usageProviders = models.view.state === "ready" ? models.view.reply.usage_providers : undefined
  const draft = () => draftOf(fields, target, kind, reply.presets, usageProviders !== undefined)
  const { list, open: openList, retry } = useEndpointModels(models, kind, reply, fields, target)
  const listed = list?.state === "listed" ? list.models : []
  const widths = listed.find((model) => model.id === fields.model.trim())?.widths ?? []
  const pickModel = (id: string) => {
    const model = listed.find((offered) => offered.id === id)
    if (model) set({ model: id, dimensions: dimensionsFor(model, fields.dimensions) })
  }

  const runTest = async () => {
    setChecked(true)
    if (!valid) return
    const refused = keyNeededForTest(fields, target)
    if (refused !== null) {
      setTest({ state: "refused", message: refused })
      return
    }
    setTest({ state: "testing" })
    setTest(await models.test(kind, name, draft()))
  }

  const submit = async (event: FormEvent) => {
    event.preventDefault()
    setChecked(true)
    if (!valid || stale || opened === null) return
    setSaving(true)
    const outcome = await models.save(kind, name, draft(), opened)
    setSaving(false)
    if (outcome.saved) {
      done()
      return
    }
    setStale(outcome.stale)
    setFailure(outcome.stale ? null : outcome.message)
    if (outcome.plainHttp) setAskConsent(true)
  }

  /** Shows the endpoint as the node holds it now, or closes when it is gone, and saves against that. */
  const reload = () => {
    if (target.kind === "edit") {
      const latest = reply.endpoints.find((endpoint) => endpoint.name === target.endpoint.name)
      if (latest === undefined) {
        done()
        return
      }
      const refreshed = { kind: "edit", endpoint: latest } as const
      setTarget(refreshed)
      setFields(fieldsOf(refreshed, taken, reply.protocols))
      setTest(null)
    }
    setOpened(models.revision)
    setStale(false)
  }

  const invalid = (problem: string | undefined) => ({ "aria-invalid": shown(problem) !== undefined })
  const customProtocol = preset === null && reply.protocols.length > 1
  const consent = needsConsent(fields.baseUrl) || askConsent
  const modelField = { id: `${id}-model`, value: fields.model, "aria-describedby": `${id}-model-hint`, ...invalid(problems.model), className: FIELD_CLASS, "data-testid": "model-model" }
  const dimensionsField = { id: `${id}-dimensions`, inputMode: "numeric", value: fields.dimensions, "aria-describedby": `${id}-dimensions-hint`, ...invalid(problems.dimensions), className: FIELD_CLASS, "data-testid": "model-dimensions" } as const
  return (
    <DialogForm onSubmit={(event) => void submit(event)} noValidate data-testid="model-form">
      <DialogBody className="flex flex-col gap-3">
        {target.kind === "new" && (
          <Field id={`${id}-name`} label={NAME_LABEL} hint={NAME_HINT} problem={shown(problems.name)}>
            <Input id={`${id}-name`} autoComplete="off" spellCheck={false} autoCapitalize="none" value={fields.name} onChange={(event) => set({ name: event.target.value })} aria-describedby={`${id}-name-hint`} {...invalid(problems.name)} className={FIELD_CLASS} data-testid="model-name" />
          </Field>
        )}
        {customProtocol && (
          <div className="flex flex-col gap-1 text-sm">
            <span id={`${id}-protocol`} className="font-medium">{PROTOCOL_LABEL}</span>
            <Select value={fields.protocol} onValueChange={(protocol) => set({ protocol })}>
              <SelectTrigger aria-labelledby={`${id}-protocol`} className={`w-full ${FIELD_CLASS}`} data-testid="model-protocol">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {reply.protocols.map((protocol) => <SelectItem key={protocol} value={protocol}>{protocolLabel(protocol)}</SelectItem>)}
              </SelectContent>
            </Select>
          </div>
        )}
        {asksBaseUrl(target, reply.presets) && (
          <Field id={`${id}-url`} label={BASE_URL_LABEL} hint={BASE_URL_HINT} problem={shown(problems.baseUrl)}>
            <Input id={`${id}-url`} type="url" inputMode="url" autoComplete="off" spellCheck={false} autoCapitalize="none" value={fields.baseUrl} onChange={(event) => set({ baseUrl: event.target.value })} aria-describedby={`${id}-url-hint`} {...invalid(problems.baseUrl)} className={FIELD_CLASS} data-testid="model-base-url" />
          </Field>
        )}
        {consent && (
          <div className="flex items-start gap-2 rounded-lg border border-amber-500/30 bg-amber-500/5 p-2.5 text-sm" data-testid="model-plain-http">
            <Checkbox id={`${id}-http`} checked={fields.allowHttp} onCheckedChange={(allowHttp) => set({ allowHttp: allowHttp === true })} aria-describedby={`${id}-http-detail`} aria-invalid={shown(problems.allowHttp) !== undefined} className="mt-0.5 pointer-coarse:mt-0" data-testid="model-allow-http" />
            <div className="flex flex-col gap-0.5">
              <label htmlFor={`${id}-http`} className="font-medium">{PLAIN_HTTP_LABEL}</label>
              <span id={`${id}-http-detail`} className="text-xs text-muted-foreground">{PLAIN_HTTP_DETAIL}</span>
              {shown(problems.allowHttp) && <span className="text-xs text-destructive">{shown(problems.allowHttp)}</span>}
            </div>
          </div>
        )}
        <Field
          id={modelField.id}
          label={MODEL_LABEL}
          hint={models.canList ? listHint(list) : MODEL_HINT}
          problem={shown(problems.model)}
          action={list?.state === "failed" && <Button type="button" variant="link" size="xs" className="h-auto p-0 pointer-coarse:min-h-11" onClick={() => void retry()} data-testid="model-list-retry">{LIST_AGAIN}</Button>}
        >
          {models.canList ? (
            <Combobox {...modelField} groups={modelGroups(listed)} listLabel={LISTED_MODELS} onType={(model) => set({ model })} onPick={pickModel} onOpen={openList} />
          ) : (
            <Input autoComplete="off" spellCheck={false} autoCapitalize="none" {...modelField} onChange={(event) => set({ model: event.target.value })} />
          )}
        </Field>
        {asksDimensions(kind, target, reply.presets) && (
          <Field id={dimensionsField.id} label={DIMENSIONS_LABEL} hint={DIMENSIONS_HINT} problem={shown(problems.dimensions)}>
            {widths.length > 0 ? (
              <Combobox {...dimensionsField} groups={[{ options: widths.map((width) => ({ value: String(width), label: String(width) })) }]} listLabel={LISTED_WIDTHS} onType={(dimensions) => set({ dimensions })} onPick={(dimensions) => set({ dimensions })} />
            ) : (
              <Input autoComplete="off" {...dimensionsField} onChange={(event) => set({ dimensions: event.target.value })} />
            )}
          </Field>
        )}
        {usageProviders && (
          <div className="flex flex-col gap-1 text-sm">
            <span id={`${id}-usage`} className="font-medium">{USAGE_PROVIDER_LABEL}</span>
            <Select value={fields.usageProvider === "" ? AUTOMATIC : fields.usageProvider} onValueChange={(chosen) => set({ usageProvider: chosen === AUTOMATIC ? "" : chosen })}>
              <SelectTrigger aria-labelledby={`${id}-usage`} aria-describedby={`${id}-usage-hint`} className={`w-full ${FIELD_CLASS}`} data-testid="model-usage-provider">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value={AUTOMATIC}>{automaticUsageProvider(defaultUsageProvider(fields, target, reply.presets), usageProviders)}</SelectItem>
                {fields.usageProvider !== "" && !usageProviders.some((provider) => provider.slug === fields.usageProvider) && <SelectItem value={fields.usageProvider}>{fields.usageProvider}</SelectItem>}
                {usageProviders.map((provider) => <SelectItem key={provider.slug} value={provider.slug}>{provider.name}</SelectItem>)}
              </SelectContent>
            </Select>
            <span id={`${id}-usage-hint`} className="text-xs text-muted-foreground">{USAGE_PROVIDER_HINT}</span>
          </div>
        )}
        {takesKey(fields.protocol) ? (
        <Field
          id={`${id}-key`}
          label={KEY_LABEL}
          hint={keyHint(target, preset, reply.key_references === true)}
          aside={preset?.key_url && (
            <a className="ml-auto inline-flex items-center gap-1 text-xs text-primary underline-offset-2 hover:underline" href={preset.key_url} target="_blank" rel="noreferrer" data-dense data-testid="model-get-key">
              {GET_KEY}
              <ExternalLinkIcon aria-hidden className="size-3" />
            </a>
          )}
        >
          <Input id={`${id}-key`} type={isWholeReference(fields.key) ? "text" : "password"} autoComplete="off" spellCheck={false} value={fields.key} disabled={fields.keyless} onChange={(event) => set({ key: event.target.value })} aria-describedby={`${id}-key-hint`} className={FIELD_CLASS} data-testid="model-key" />
        </Field>
        ) : (
          <div className="flex flex-col gap-1 text-sm" data-testid="model-sign-in">
            <span className="font-medium">{SIGN_IN_LABEL}</span>
            <span className="text-xs text-muted-foreground">{SIGN_IN_HINT}</span>
          </div>
        )}
        {takesKey(fields.protocol) && (
          <div className="flex items-start gap-2 text-sm" data-testid="model-keyless">
            <Checkbox id={`${id}-keyless`} checked={fields.keyless} onCheckedChange={(keyless) => set({ keyless: keyless === true, key: "" })} aria-describedby={`${id}-keyless-detail`} className="mt-0.5 pointer-coarse:mt-0" data-testid="model-keyless-check" />
            <div className="flex flex-col gap-0.5">
              <label htmlFor={`${id}-keyless`} className="font-medium">{KEYLESS_LABEL}</label>
              <span id={`${id}-keyless-detail`} className="text-xs text-muted-foreground">{KEYLESS_DETAIL}</span>
            </div>
          </div>
        )}
        {test && <TestLine test={test} />}
        {failure && <Notice tone="danger" role="alert" data-testid="model-failed">{failure}</Notice>}
        {stale && (
          <Notice tone="warning" role="alert" data-testid="model-stale" action={<Button type="button" size="sm" variant="outline" className={FIELD_CLASS} onClick={reload} data-testid="model-reload">{RELOAD}</Button>}>
            {STALE_FORM}
          </Notice>
        )}
      </DialogBody>
      <DialogFooter className="flex-row flex-wrap gap-2 sm:justify-between">
        {back ? <Button type="button" variant="ghost" className={FIELD_CLASS} onClick={back} data-testid="model-back">{BACK}</Button> : <span />}
        <div className="ml-auto flex gap-2">
          {models.canTest && <Button type="button" variant="outline" className={FIELD_CLASS} disabled={test?.state === "testing"} onClick={() => void runTest()} data-testid="model-test">{TEST}</Button>}
          <Button type="submit" className={FIELD_CLASS} disabled={saving || stale} data-testid="model-save">{SAVE}</Button>
        </div>
      </DialogFooter>
    </DialogForm>
  )
}

/** Adds an endpoint of `kind`: a preset picked from a searchable list, then its short form. */
export function AddEndpointDialog({ kind, reply, models }: { kind: ModelClass; reply: ClassReply; models: NodeModels }) {
  const [open, setOpen] = useState(false)
  const [target, setTarget] = useState<FormTarget | null>(null)
  const openChange = (next: boolean) => {
    setOpen(next)
    if (!next) setTarget(null)
  }
  return (
    <Dialog open={open} onOpenChange={openChange}>
      <DialogTrigger asChild>
        <Button size="sm" variant="outline" className={FIELD_CLASS} aria-label={ADD_TITLES[kind]} data-testid={`models-add-${kind}`}>
          <PlusIcon />
          {ADD_MODEL}
        </Button>
      </DialogTrigger>
      <DialogContent className="sm:max-w-md" onEscapeKeyDown={(event) => keepsEscape(event.target) && event.preventDefault()} data-testid="model-dialog">
        <DialogHeader>
          <DialogHelpTitle topic={CLASS_HELP[kind]}>{target?.kind === "new" ? (target.preset?.label ?? CUSTOM_ENDPOINT) : ADD_TITLES[kind]}</DialogHelpTitle>
          <DialogDescription>{target === null ? PICK_DETAIL : FORM_DETAIL}</DialogDescription>
        </DialogHeader>
        {target === null ? (
          <DialogBody>
            <PresetPicker presets={reply.presets} choose={(preset) => setTarget({ kind: "new", preset })} />
          </DialogBody>
        ) : (
          <EndpointForm kind={kind} reply={reply} target={target} models={models} back={() => setTarget(null)} done={() => openChange(false)} />
        )}
      </DialogContent>
    </Dialog>
  )
}

/** Edits a saved endpoint. Its name stays, and a blank key keeps the saved one. */
export function EditEndpointDialog({ kind, reply, target, models, close }: { kind: ModelClass; reply: ClassReply; target: Extract<FormTarget, { kind: "edit" }> | null; models: NodeModels; close: () => void }) {
  return (
    <Dialog open={target !== null} onOpenChange={(next) => { if (!next) close() }}>
      <DialogContent className="sm:max-w-md" onEscapeKeyDown={(event) => keepsEscape(event.target) && event.preventDefault()} data-testid="model-dialog">
        <DialogHeader>
          <DialogHelpTitle topic={CLASS_HELP[kind]}>{target === null ? "" : editTitle(target.endpoint.name)}</DialogHelpTitle>
          <DialogDescription>{FORM_DETAIL}</DialogDescription>
        </DialogHeader>
        {target && <EndpointForm key={target.endpoint.name} kind={kind} reply={reply} target={target} models={models} done={close} />}
      </DialogContent>
    </Dialog>
  )
}
