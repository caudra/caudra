import { useId, useState, type FormEvent, type ReactNode } from "react"
import { PlusIcon } from "lucide-react"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTrigger } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { DialogHelpTitle } from "#web/docs/help-button"
import { useAddProvider } from "@/headless/use-hub-provider-accounts"
import { baseUrlProblem, parsedModels, PROTOCOL_LABELS, tooManyModels } from "@/hub-provider-accounts/text"

export const ADD_PROVIDER = "Add custom provider"
export const ADD_PROVIDER_DETAIL = "An endpoint that speaks one of the protocols below, such as a local server or a company gateway. Nodes you lend its accounts to send their requests to its base URL."
export const NAME_LABEL = "Name"
export const NAME_HINT = "Its name in lists. The provider's slug comes from it."
export const PROTOCOL_LABEL = "Protocol"
export const BASE_URL_LABEL = "Base URL"
export const BASE_URL_PLACEHOLDER = "https://llm.example.com/v1"
export const BASE_URL_HINT = "The address its API answers at, often ending in /v1."
export const MODELS_LABEL = "Models"
export const MODELS_HINT = "Model names, separated by commas. Leave empty to ask the endpoint for its list."
export const KEY_LABEL = "API key"
export const KEY_HINT = "Optional. Without one, nodes call the endpoint with no key."
export const SAVE_PROVIDER = "Add provider"
export const NAME_EMPTY = "Enter a name."
const DEFAULT_PROTOCOL = "openai"

function Field({ id, label, hint, problem, children }: { id: string; label: string; hint: string; problem: string | null; children: ReactNode }) {
  return (
    <div className="flex flex-col gap-1 text-sm">
      <label htmlFor={id} className="font-medium">{label}</label>
      {children}
      <span id={`${id}-hint`} className={problem === null ? "text-xs text-muted-foreground" : "text-xs text-destructive"}>{problem ?? hint}</span>
    </div>
  )
}

/** Adds a custom provider to the hub's providers.toml, with its key saved as an ordinary account when one is given. */
export function AddProviderDialog({ onAdded }: { onAdded: (slug: string) => void }) {
  const id = useId()
  const [open, setOpen] = useState(false)
  const [name, setName] = useState("")
  const [protocol, setProtocol] = useState(DEFAULT_PROTOCOL)
  const [baseUrl, setBaseUrl] = useState("")
  const [models, setModels] = useState("")
  const [key, setKey] = useState("")
  const [checked, setChecked] = useState(false)
  const { add, saving, failure } = useAddProvider()
  const declared = parsedModels(models)
  const problems = {
    name: name.trim() === "" ? NAME_EMPTY : null,
    baseUrl: baseUrlProblem(baseUrl),
    models: tooManyModels(declared),
  }
  const shown = (problem: string | null) => (checked ? problem : null)
  const reset = () => {
    setName("")
    setProtocol(DEFAULT_PROTOCOL)
    setBaseUrl("")
    setModels("")
    setKey("")
    setChecked(false)
  }
  const openChange = (next: boolean) => {
    setOpen(next)
    if (!next) reset()
  }
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    setChecked(true)
    if (Object.values(problems).some((problem) => problem !== null)) return
    const added = await add({ name: name.trim(), protocol, base_url: baseUrl.trim(), models: declared }, key.trim())
    if (added === null) return
    onAdded(added)
    openChange(false)
  }
  const invalid = (problem: string | null) => ({ "aria-invalid": shown(problem) !== null })
  return (
    <Dialog open={open} onOpenChange={openChange}>
      <DialogTrigger asChild>
        <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" title={ADD_PROVIDER} data-testid="hub-add-provider">
          <PlusIcon />
          <span className="max-sm:sr-only">{ADD_PROVIDER}</span>
        </Button>
      </DialogTrigger>
      <DialogContent className="sm:max-w-md" data-testid="hub-provider-form">
        <form className="contents" onSubmit={(event) => void submit(event)} noValidate>
          <DialogHeader>
            <DialogHelpTitle topic="hub-custom-provider">{ADD_PROVIDER}</DialogHelpTitle>
            <DialogDescription>{ADD_PROVIDER_DETAIL}</DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-3">
            <Field id={`${id}-name`} label={NAME_LABEL} hint={NAME_HINT} problem={shown(problems.name)}>
              <Input id={`${id}-name`} autoComplete="off" spellCheck={false} value={name} onChange={(event) => setName(event.target.value)} aria-describedby={`${id}-name-hint`} {...invalid(problems.name)} className="pointer-coarse:min-h-11" data-testid="provider-name" />
            </Field>
            <div className="flex flex-col gap-1 text-sm">
              <span id={`${id}-protocol`} className="font-medium">{PROTOCOL_LABEL}</span>
              <Select value={protocol} onValueChange={setProtocol}>
                <SelectTrigger aria-labelledby={`${id}-protocol`} className="pointer-coarse:min-h-11" data-testid="provider-protocol">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {Object.entries(PROTOCOL_LABELS).map(([value, label]) => <SelectItem key={value} value={value}>{label}</SelectItem>)}
                </SelectContent>
              </Select>
            </div>
            <Field id={`${id}-url`} label={BASE_URL_LABEL} hint={BASE_URL_HINT} problem={shown(problems.baseUrl)}>
              <Input id={`${id}-url`} type="url" inputMode="url" autoComplete="off" spellCheck={false} autoCapitalize="none" placeholder={BASE_URL_PLACEHOLDER} value={baseUrl} onChange={(event) => setBaseUrl(event.target.value)} aria-describedby={`${id}-url-hint`} {...invalid(problems.baseUrl)} className="pointer-coarse:min-h-11" data-testid="provider-base-url" />
            </Field>
            <Field id={`${id}-models`} label={MODELS_LABEL} hint={MODELS_HINT} problem={shown(problems.models)}>
              <Input id={`${id}-models`} autoComplete="off" spellCheck={false} value={models} onChange={(event) => setModels(event.target.value)} aria-describedby={`${id}-models-hint`} {...invalid(problems.models)} className="pointer-coarse:min-h-11" data-testid="provider-models" />
            </Field>
            <Field id={`${id}-key`} label={KEY_LABEL} hint={KEY_HINT} problem={null}>
              <Input id={`${id}-key`} type="password" autoComplete="off" spellCheck={false} value={key} onChange={(event) => setKey(event.target.value)} aria-describedby={`${id}-key-hint`} className="pointer-coarse:min-h-11" data-testid="provider-key" />
            </Field>
            {failure && <Notice tone="danger" role="alert" data-testid="provider-failed">{failure}</Notice>}
          </DialogBody>
          <DialogFooter>
            <Button type="submit" disabled={saving} className="pointer-coarse:min-h-11" data-testid="provider-save">{SAVE_PROVIDER}</Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
