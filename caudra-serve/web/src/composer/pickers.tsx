import type { SessionConfigOption } from "@agentclientprotocol/sdk"
import {
  ChevronDownIcon,
  ClipboardListIcon,
  HammerIcon,
  ShieldAlertIcon,
  ShieldCheckIcon,
  StarIcon,
  WorkflowIcon,
  type LucideIcon
} from "lucide-react"
import { useId, useState, type ReactNode } from "react"
import { toast } from "sonner"
import { modelGroups, type ModelCatalog } from "@/composer/catalog"

import { omittedCount } from "@/acp/meta"
import { MODE_BUILD, MODE_OPTION, MODE_PLAN, MODEL_OPTION, PERMISSIONS_OPTION, type StartMode } from "@/acp/wire"
import { choiceName, CHOOSE_MODEL, modelDetail, NO_MATCHING_MODELS, pickerOptions, SEARCH_MODELS, SETTINGS_NOTE, type SelectOption } from "@/controls/model"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle, DialogTrigger } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectLabel,
  SelectTrigger,
  SelectValue
} from "#web/components/ui/select"
import { sessionOn, type SocketTarget } from "@/nodes/routing"
import { DEFAULT_MODE_NOTE, START_MODES } from "@/sessions/start"
import { modelsOf, sessionNode, useApp } from "@/store"

export const omittedNote = (count: number, groups: boolean) =>
  `… ${count} more ${groups ? "groups " : ""}not shown in the browser`
export const omittedSettingsNote = (count: number) => `${count} more settings not shown in the browser`
export const SESSION_OPTIONS = "Session options"
const RAISING_OPTIONS: ReadonlySet<string> = new Set([MODE_OPTION, PERMISSIONS_OPTION])
const STARTER_PICKER = "min-w-0 shrink border-transparent bg-transparent px-2 text-[0.8125rem] font-medium text-muted-foreground hover:bg-muted hover:text-foreground aria-expanded:bg-muted aria-expanded:text-foreground dark:bg-transparent dark:hover:bg-muted/50 pointer-coarse:min-h-11"
const DEFAULT_EFFORT = "use-model-default"
export const DEFAULT_EFFORT_NAME = "Default"

type Choice = { value: string; name: string; description?: string | null }

function choicesOf(option: SelectOption): Choice[] {
  return option.options.flatMap((entry) => ("group" in entry ? entry.options : [entry]))
}

export function raisedOption(option: SelectOption, value = option.currentValue): string | undefined {
  if (!RAISING_OPTIONS.has(option.id)) return undefined
  const first = choicesOf(option)[0]
  return first !== undefined && first.value !== value ? option.id : undefined
}

function Omitted({ meta, groups = false }: { meta: unknown; groups?: boolean }) {
  const count = omittedCount(meta)
  return (
    count !== null && (
      <SelectLabel className="text-muted-foreground" data-testid="picker-omitted">
        {omittedNote(count, groups)}
      </SelectLabel>
    )
  )
}

interface PickerProps {
  sessionId: string
  option: SelectOption
  ready: boolean
}

export function modeIcon(value: string): LucideIcon {
  if (value === MODE_BUILD) return HammerIcon
  if (value === MODE_PLAN) return ClipboardListIcon
  return WorkflowIcon
}

function optionIcon(option: SelectOption, value: string): LucideIcon | undefined {
  if (option.id === MODE_OPTION) return modeIcon(value)
  if (option.id === PERMISSIONS_OPTION) return raisedOption(option, value) ? ShieldAlertIcon : ShieldCheckIcon
  return undefined
}

export function pickerTip(option: SelectOption): string {
  const chosen = choicesOf(option).find((choice) => choice.value === option.currentValue)
  if (!chosen) return option.name
  const named = `${option.name}: ${chosen.name}`
  return chosen.description ? `${named}\n${chosen.description}` : named
}

function Picker({ sessionId, option, ready }: PickerProps) {
  const setOption = useApp((state) => state.setOption)
  return <OptionPicker option={option} ready={ready} choose={(value) => void setOption(sessionId, option.id, value)} />
}

/** A session option's picker as the composer bar shows it, choosing through `choose`. */
export function OptionPicker({ option, ready, choose }: { option: SelectOption; ready: boolean; choose: (value: string) => void }) {
  const raised = raisedOption(option)
  const Icon = optionIcon(option, option.currentValue)
  const item = (choice: Choice) => {
    const ChoiceIcon = optionIcon(option, choice.value)
    return (
      <SelectItem key={choice.value} value={choice.value}>
        {ChoiceIcon && <ChoiceIcon aria-hidden />}
        {choice.name}
      </SelectItem>
    )
  }
  return (
    <Select
      value={option.currentValue}
      disabled={!ready}
      onValueChange={choose}
    >
      <SelectTrigger
        className="composer-picker"
        aria-label={option.name}
        title={pickerTip(option)}
        data-raised={raised}
        data-shortens={Icon && raised !== PERMISSIONS_OPTION ? "" : undefined}
        data-testid={`picker-${option.id}`}
      >
        {Icon && <Icon aria-hidden />}
        <SelectValue>{Icon ? choiceName(option) : undefined}</SelectValue>
      </SelectTrigger>
      <SelectContent>
        {option.options.map((entry) =>
          "group" in entry ? (
            <SelectGroup key={entry.group}>
              {entry.options.map(item)}
              <Omitted meta={entry._meta} />
            </SelectGroup>
          ) : item(entry)
        )}
        {omittedCount(option._meta) !== null && (
          <SelectGroup>
            <Omitted meta={option._meta} groups={option.options.some((entry) => "group" in entry)} />
          </SelectGroup>
        )}
      </SelectContent>
    </Select>
  )
}

export function ModeChoice({ value, fallback, disabled, choose }: {
  value: StartMode
  fallback: StartMode
  disabled: boolean
  choose: (mode: StartMode) => void
}) {
  const Icon = modeIcon(value)
  return (
    <Select value={value} disabled={disabled} onValueChange={mode => choose(mode as StartMode)}>
      <SelectTrigger
        className={STARTER_PICKER}
        aria-label="Mode"
        data-testid="starter-mode"
      >
        <Icon aria-hidden />
        <SelectValue>{START_MODES.find(mode => mode.value === value)?.name}</SelectValue>
      </SelectTrigger>
      <SelectContent position="popper" align="start">
        {START_MODES.map(mode => {
          const ModeIcon = modeIcon(mode.value)
          return (
            <SelectItem key={mode.value} value={mode.value} className="min-h-11 py-1.5">
              <ModeIcon aria-hidden />
              <span className="grid">
                <span>{mode.name}{mode.value === fallback && <span className="text-muted-foreground"> · {DEFAULT_MODE_NOTE}</span>}</span>
                <span className="text-xs text-muted-foreground">{mode.description}</span>
              </span>
            </SelectItem>
          )
        })}
      </SelectContent>
    </Select>
  )
}

export function EffortChoice({ efforts, value, fallback, disabled, choose }: {
  efforts: string[]
  value?: string
  /** What the session opens on when no effort is chosen, where the node tells. */
  fallback?: string
  disabled: boolean
  choose: (effort: string | undefined) => void
}) {
  const shown = value ?? fallback ?? DEFAULT_EFFORT_NAME
  return (
    <Select value={value ?? DEFAULT_EFFORT} disabled={disabled} onValueChange={choice => choose(choice === DEFAULT_EFFORT ? undefined : choice)}>
      <SelectTrigger className={STARTER_PICKER} aria-label="Effort" title={`Effort: ${shown}`} data-testid="starter-effort">
        <SelectValue>Effort: {shown}</SelectValue>
      </SelectTrigger>
      <SelectContent position="popper" align="start">
        <SelectItem value={DEFAULT_EFFORT}>{DEFAULT_EFFORT_NAME}{fallback && <span className="text-muted-foreground"> · {fallback}</span>}</SelectItem>
        {efforts.map(effort => <SelectItem key={effort} value={effort}>{effort}</SelectItem>)}
      </SelectContent>
    </Select>
  )
}

export function providerGroups(catalog: ModelCatalog, search: string) {
  return modelGroups(catalog, search).flatMap(({ name, models }) => {
    if (models[0].favorite) return [{ key: "favorites", name, models }]
    const providers = new Map<string, typeof models>()
    for (const model of models) {
      const group = providers.get(model.provider)
      if (group) group.push(model)
      else providers.set(model.provider, [model])
    }
    return Array.from(providers, ([provider, models]) => ({ key: `provider:${provider}`, name: models[0].providerName ?? provider, models }))
  })
}

function ModelPicker({ sessionId, option, ready }: PickerProps) {
  const node = useApp((state) => sessionNode(state, sessionId))
  const target = sessionOn(node, sessionId)
  const catalog = useApp((state) => modelsOf(state, target))
  const setOption = useApp((state) => state.setOption)
  if (!catalog) return <Picker sessionId={sessionId} option={option} ready={ready} />
  return <ModelChoice target={target} catalog={catalog} value={option.currentValue} disabled={!ready}
    choose={id => void setOption(sessionId, MODEL_OPTION, id)} />
}

/** The dialog a model is picked in, which `trigger` opens in place of the button that names `value`. */
export function ModelChoice({ target, catalog, value, disabled, choose, starter, trigger }: {
  target: SocketTarget
  catalog: ModelCatalog
  value: string
  disabled: boolean
  choose: (id: string) => void
  starter?: boolean
  trigger?: ReactNode
}) {
  const refreshModels = useApp((state) => state.refreshModels)
  const favoriteModel = useApp((state) => state.favoriteModel)
  const [open, setOpen] = useState(false)
  const [search, setSearch] = useState("")
  const current = catalog.models.find((model) => model.id === value)
  const groups = providerGroups(catalog, search)
  return (
    <Dialog
      open={open}
      onOpenChange={(value) => {
        setOpen(value)
        setSearch("")
        if (value) void refreshModels(target)
      }}
    >
      <DialogTrigger asChild>
        {trigger ?? <Button
          type="button"
          variant={starter ? "ghost" : "outline"}
          className={starter ? "min-w-0 max-w-52 shrink px-2 text-[0.8125rem] text-muted-foreground pointer-coarse:min-h-11" : "composer-picker"}
          disabled={disabled}
          aria-label="Model"
          title={current?.name ?? value}
          data-testid={starter ? "starter-model" : "picker-model"}
        >
          <span className="truncate">{current?.name ?? value}</span>
          <ChevronDownIcon />
        </Button>}
      </DialogTrigger>
      <DialogContent className="max-h-[85dvh]">
        <DialogHeader>
          <DialogTitle>{CHOOSE_MODEL}</DialogTitle>
          <DialogDescription>Models available on this server.</DialogDescription>
        </DialogHeader>
        <Input
          aria-label={SEARCH_MODELS}
          placeholder={`${SEARCH_MODELS}…`}
          value={search}
          onChange={(event) => setSearch(event.target.value)}
          className="shrink-0"
        />
        <DialogBody key={search} className="overscroll-contain">
          <ul aria-label="Models">
            {groups.map((group) => (
              <li key={group.key}>
                <Sticky className="px-3 py-2 text-xs font-medium text-muted-foreground">
                  <h3>{group.name}</h3>
                </Sticky>
                <ul aria-label={group.name}>
                  {group.models.map((model) => (
                    <li key={model.id} className="flex min-w-0 items-center gap-1">
                      <Button
                        type="button"
                        variant={model.id === value ? "secondary" : "ghost"}
                        className="h-auto min-h-11 min-w-0 flex-1 justify-start py-2 text-left"
                        onClick={() => {
                          choose(model.id)
                          setOpen(false)
                        }}
                      >
                        <span className="min-w-0">
                          <span className="block truncate">{model.name}</span>
                          <span className="block truncate text-xs text-muted-foreground">{model.favorite ? modelDetail(model) : `${model.contextWindow.toLocaleString()} context`}</span>
                        </span>
                      </Button>
                      <Button
                        type="button"
                        variant="ghost"
                        className="size-11 shrink-0"
                        aria-label={`${model.favorite ? "Unstar" : "Star"} ${model.name}`}
                        aria-pressed={model.favorite ?? false}
                        onClick={() => {
                          void favoriteModel(model.id, !model.favorite, target).catch((error) =>
                            toast.error(error instanceof Error ? error.message : "Could not update favorites.")
                          )
                        }}
                      >
                        <StarIcon className={model.favorite ? "fill-current" : ""} />
                      </Button>
                    </li>
                  ))}
                </ul>
              </li>
            ))}
            {groups.length === 0 && <li className="p-3 text-sm text-muted-foreground">{NO_MATCHING_MODELS}</li>}
          </ul>
        </DialogBody>
      </DialogContent>
    </Dialog>
  )
}

function Options({ sessionId, options, ready }: { sessionId: string; options: SessionConfigOption[]; ready: boolean }) {
  return pickerOptions(options).map((option) =>
    option.id === MODEL_OPTION ? (
      <ModelPicker key={option.id} sessionId={sessionId} option={option} ready={ready} />
    ) : (
      <Picker key={option.id} sessionId={sessionId} option={option} ready={ready} />
    )
  )
}

export function Pickers({
  sessionId,
  options,
  omitted,
  ready
}: {
  sessionId: string
  options: SessionConfigOption[]
  omitted: number | null
  ready: boolean
}) {
  const note = useId()
  return (
    <div className="composer-pickers" role="group" aria-label={SESSION_OPTIONS} aria-describedby={note}>
      <p id={note} className="sr-only">{SETTINGS_NOTE}</p>
      <Options sessionId={sessionId} options={options} ready={ready} />
      {omitted !== null && (
        <span className="composer-omitted" title={omittedSettingsNote(omitted)} data-testid="settings-omitted">
          <span aria-hidden>+{omitted}</span>
          <span className="sr-only">{omittedSettingsNote(omitted)}</span>
        </span>
      )}
    </div>
  )
}
