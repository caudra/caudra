import type { SessionConfigOption } from "@agentclientprotocol/sdk"
import { ChevronDownIcon, SlidersHorizontalIcon, StarIcon } from "lucide-react"
import { useState } from "react"
import { toast } from "sonner"
import { modelGroups } from "@/composer/catalog"

import { omittedCount } from "@/acp/meta"
import { EFFORT_OPTION, MODE_OPTION, MODEL_OPTION, PERMISSIONS_OPTION } from "@/acp/wire"
import { CHOOSE_MODEL, NO_MATCHING_MODELS, SEARCH_MODELS, SETTINGS_NOTE } from "@/controls/model"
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
import { modelsOf, sessionNode, useApp } from "@/store"

const PICKERS = [MODEL_OPTION, EFFORT_OPTION, MODE_OPTION, PERMISSIONS_OPTION]
type SelectOption = Extract<SessionConfigOption, { type: "select" }>
export const omittedNote = (count: number, groups: boolean) =>
  `… ${count} more ${groups ? "groups " : ""}not shown in the browser`
export const omittedSettingsNote = (count: number) => `${count} more settings not shown in the browser`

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

function Picker({ sessionId, option, ready }: PickerProps) {
  const setOption = useApp((state) => state.setOption)
  return (
    <Select
      value={option.currentValue}
      disabled={!ready}
      onValueChange={(value) => void setOption(sessionId, option.id, value)}
    >
      <SelectTrigger
        className="composer-picker"
        aria-label={option.name}
        data-testid={`picker-${option.id}`}
      >
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {option.options.map((entry) =>
          "group" in entry ? (
            <SelectGroup key={entry.group}>
              {entry.options.map((choice) => (
                <SelectItem key={choice.value} value={choice.value}>
                  {choice.name}
                </SelectItem>
              ))}
              <Omitted meta={entry._meta} />
            </SelectGroup>
          ) : (
            <SelectItem key={entry.value} value={entry.value}>
              {entry.name}
            </SelectItem>
          )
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

function ModelPicker({ sessionId, option, ready }: PickerProps) {
  const node = useApp((state) => sessionNode(state, sessionId))
  const instance = useApp((state) => state.sessions[sessionId]?.instance)
  const catalog = useApp((state) => modelsOf(state, node, instance))
  const refreshModels = useApp((state) => state.refreshModels)
  const favoriteModel = useApp((state) => state.favoriteModel)
  const setOption = useApp((state) => state.setOption)
  const [open, setOpen] = useState(false)
  const [search, setSearch] = useState("")
  if (!catalog) return <Picker sessionId={sessionId} option={option} ready={ready} />
  const current = catalog.models.find((model) => model.id === option.currentValue)
  const groups = modelGroups(catalog, search)
  return (
    <Dialog
      open={open}
      onOpenChange={(value) => {
        setOpen(value)
        setSearch("")
        if (value) void refreshModels(node, instance)
      }}
    >
      <DialogTrigger asChild>
        <Button
          type="button"
          variant="outline"
          className="composer-picker"
          disabled={!ready}
          aria-label="Model"
          data-testid="picker-model"
        >
          <span className="truncate">{current?.name ?? option.currentValue}</span>
          <ChevronDownIcon />
        </Button>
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
        <DialogBody className="overscroll-contain">
          <ul aria-label="Models">
            {groups.map((group) => (
              <li key={group.name}>
                <h3 className="px-3 py-2 text-xs font-medium text-muted-foreground">{group.name}</h3>
                <ul aria-label={group.name}>
                  {group.models.map((model) => (
                    <li key={model.id} className="flex min-w-0 items-center gap-1">
                      <Button
                        type="button"
                        variant={model.id === option.currentValue ? "secondary" : "ghost"}
                        className="h-auto min-h-11 min-w-0 flex-1 justify-start py-2 text-left"
                        onClick={() => {
                          void setOption(sessionId, MODEL_OPTION, model.id)
                          setOpen(false)
                        }}
                      >
                        <span className="min-w-0">
                          <span className="block truncate">{model.name}</span>
                          <span className="block truncate text-xs text-muted-foreground">
                            {model.provider} · {model.contextWindow.toLocaleString()} context
                          </span>
                        </span>
                      </Button>
                      <Button
                        type="button"
                        variant="ghost"
                        className="size-11 shrink-0"
                        aria-label={`${model.favorite ? "Unstar" : "Star"} ${model.name}`}
                        aria-pressed={model.favorite ?? false}
                        onClick={() => {
                          void favoriteModel(model.id, !model.favorite, node, instance).catch((error) =>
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
  return PICKERS.flatMap((id) =>
    options.filter((option): option is SelectOption => option.id === id && option.type === "select")
  ).map((option) =>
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
  return (
    <div className="min-w-0 flex-1">
      <div className="composer-wide-settings">
        <Options sessionId={sessionId} options={options} ready={ready} />
      </div>
      <Dialog>
        <DialogTrigger asChild>
          <Button
            type="button"
            variant="ghost"
            className="composer-compact-settings h-8 pointer-coarse:h-11"
            aria-label="Session settings"
          >
            <SlidersHorizontalIcon />
            <span className="composer-settings-label">Settings</span>
          </Button>
        </DialogTrigger>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>Session settings</DialogTitle>
            <DialogDescription>{SETTINGS_NOTE}</DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-3">
            <Options sessionId={sessionId} options={options} ready={ready} />
          </DialogBody>
        </DialogContent>
      </Dialog>
      {omitted !== null && (
        <span className="text-xs text-muted-foreground" data-testid="settings-omitted">
          {omittedSettingsNote(omitted)}
        </span>
      )}
    </div>
  )
}
