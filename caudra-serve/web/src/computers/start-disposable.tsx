import { useEffect, useId, useRef, useState, type FormEvent } from "react"
import { ChevronDownIcon, LoaderCircleIcon, TimerIcon, WifiOffIcon } from "lucide-react"
import { toast } from "sonner"

import type { ComputerRefusal, DisposableRequest, LaunchAction } from "@/computers/api"
import {
  AT_THE_LATEST,
  COMMAND,
  COMMAND_HINT,
  commandArgv,
  DEFAULT_LIFETIME,
  DESKTOP,
  DESKTOP_DETAIL,
  disposableSources,
  disposableSummary,
  ENDS_AFTER,
  endsHint,
  IMAGES_GROUP,
  LAUNCHES_UNSUPPORTED,
  launchesOutdated,
  LIFETIMES,
  lifetimeText,
  NETWORK,
  NO_DISPOSABLE_SOURCE,
  OFFLINE,
  OFFLINE_DETAIL,
  OPEN,
  OPEN_IT,
  READING_SOURCES,
  RUN_COMMAND,
  RUN_COMMAND_DETAIL,
  SIZE,
  sizeText,
  SOURCE,
  START_DISPOSABLE,
  START_DISPOSABLE_DETAIL,
  STARTING,
  TEMPLATES_GROUP,
  TERMINAL,
  TERMINAL_DETAIL,
  type LaunchView,
  type SourceOption,
} from "@/computers/launches"
import { CURRENT, readyText, templatesOf } from "@/computers/templates"
import { useWatchTemplates } from "@/headless/use-computers"
import type { NodeId } from "@/lib/node"
import { isComputerRefusal, machineLabel, nodeComputers, useApp } from "@/store"
import { ServerText } from "#web/components/server-text"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "#web/components/ui/collapsible"
import { Select, SelectContent, SelectGroup, SelectItem, SelectLabel, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Sheet, SheetBody, SheetContent, SheetDescription, SheetFooter, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { Textarea } from "#web/components/ui/textarea"
import { Field } from "#web/env/env-sections"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { useClock } from "#web/hooks/use-now"
import { useOpenComputerDesktop, useOpenComputerTerminal, useShowComputers } from "./address"
import { CANCEL, MachineSelect } from "./create-dialog"
import { sentence } from "./parts"
import { ChoiceCards, KEEPS_STARTING, SizeFields, sizeOf, typedSize, type SizeDraft } from "./template-dialogs"

const MINUTE_MS = 60_000
/** Where the last source a disposable computer started from is kept, which the sheet picks first next time. */
const RECENT_KEY = "caudra-disposable-source"

/** What the sheet starts from: the machine and, when given, the source's key. */
export interface DisposableStart {
  node: NodeId
  source?: string
}

function recentSource(): string | null {
  try {
    return localStorage.getItem(RECENT_KEY)
  } catch {
    return null
  }
}

function keepRecent(key: string) {
  try {
    localStorage.setItem(RECENT_KEY, key)
  } catch {
    return
  }
}

/** The source and view choices, after the node answered templates in this page's launch protocol. */
function useSources(node: NodeId) {
  const readImages = useApp((state) => state.readComputerImages)
  const catalog = useApp((state) => nodeComputers(state, node).templates)
  const images = useApp((state) => nodeComputers(state, node).images)
  const listing = useApp((state) => nodeComputers(state, node).listing)
  useWatchTemplates(node)
  useEffect(() => void readImages(node), [readImages, node])
  return { sources: disposableSources(templatesOf(catalog), images, listing), read: images !== null && catalog !== null }
}

/** Why `node` starts no disposable computer, null once it can or while its answers are still on their way. */
function useUnavailable(node: NodeId): string | null {
  const machine = useApp((state) => machineLabel(state, node)) ?? node
  const catalog = useApp((state) => nodeComputers(state, node).templates)
  if (catalog === null) return null
  if (catalog.state === "unsupported") return LAUNCHES_UNSUPPORTED
  if (catalog.state === "outdated" || !catalog.launches) return launchesOutdated(machine)
  return null
}

function SourceSelect({ sources, value, choose, disabled }: { sources: SourceOption[]; value: string; choose: (key: string) => void; disabled: boolean }) {
  const id = useId()
  const templates = sources.filter((option) => option.source.kind === "template")
  const images = sources.filter((option) => option.source.kind === "image")
  const item = (option: SourceOption) => (
    <SelectItem key={option.key} value={option.key} className="pointer-coarse:min-h-11" data-testid="disposable-source-option">
      <span className="min-w-0 truncate">{option.label}</span>
      {option.current && <span className="ml-auto pl-3 text-xs text-muted-foreground">{CURRENT}</span>}
    </SelectItem>
  )
  return (
    <div className="flex flex-col gap-1 text-sm">
      <span id={`${id}-source`} className="font-medium">{SOURCE}</span>
      <Select value={value} disabled={disabled} onValueChange={choose}>
        <SelectTrigger aria-labelledby={`${id}-source`} className="w-full pointer-coarse:min-h-11" data-testid="disposable-source"><SelectValue /></SelectTrigger>
        <SelectContent>
          {templates.length > 0 && <SelectGroup><SelectLabel>{TEMPLATES_GROUP}</SelectLabel>{templates.map(item)}</SelectGroup>}
          {images.length > 0 && <SelectGroup><SelectLabel>{IMAGES_GROUP}</SelectLabel>{images.map(item)}</SelectGroup>}
        </SelectContent>
      </Select>
    </div>
  )
}

/** Desktop, terminal or one command, as radio cards. A source without a desktop offers no desktop. */
function ViewChoice({ view, choose, desktop, disabled }: { view: LaunchView; choose: (view: LaunchView) => void; desktop: boolean; disabled: boolean }) {
  const choices = [
    ...(desktop ? [{ value: "desktop" as const, label: DESKTOP, detail: DESKTOP_DETAIL }] : []),
    { value: "terminal" as const, label: TERMINAL, detail: TERMINAL_DETAIL },
    { value: "task" as const, label: RUN_COMMAND, detail: RUN_COMMAND_DETAIL },
  ]
  return <ChoiceCards label={OPEN} choices={choices} value={view} choose={choose} disabled={disabled} />
}

/** Starts a fresh disposable computer on one of `machines`: from a template version or an image, opening its desktop or a
 * terminal once ready or running one command until it exits, offline, and deleted after the chosen lifetime. */
export function StartDisposableSheet({ machines, start, close }: { machines: NodeId[]; start?: DisposableStart; close: () => void }) {
  const id = useId()
  const returnFocus = useFocusReturn(true)
  const [picked, setPicked] = useState<NodeId | null>(start?.node ?? null)
  const node = picked !== null && machines.includes(picked) ? picked : machines[0]!
  const { sources, read } = useSources(node)
  const unavailable = useUnavailable(node)
  const launch = useApp((state) => state.launchComputer)
  const openDesktop = useOpenComputerDesktop()
  const openTerminal = useOpenComputerTerminal()
  const showComputers = useShowComputers()
  const [chosen, setChosen] = useState<string | null>(start?.source ?? null)
  const option = sources.find((candidate) => candidate.key === chosen) ?? sources.find((candidate) => candidate.key === recentSource()) ?? sources[0]
  const [asked, setAsked] = useState<LaunchView>("desktop")
  const view = asked === "desktop" && !option?.desktop ? "terminal" : asked
  const [command, setCommand] = useState("")
  const [minutes, setMinutes] = useState<number>(DEFAULT_LIFETIME)
  const [typed, setTyped] = useState<SizeDraft | null>(null)
  const size = typed ?? (option ? typedSize(option.size) : null)
  const [busy, setBusy] = useState(false)
  const [failure, setFailure] = useState<ComputerRefusal | null>(null)
  const open = useRef(true)
  useEffect(() => {
    open.current = true
    return () => {
      open.current = false
    }
  }, [])
  const deadline = useClock((now) => Math.ceil((now + minutes * MINUTE_MS) / MINUTE_MS) * MINUTE_MS)
  const sized = size && sizeOf(size)
  const ready = !busy && unavailable === null && option !== undefined && sized !== null && (view !== "task" || command.trim() !== "")
  const choose = (key: string) => {
    setChosen(key)
    setTyped(null)
  }
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (!ready || !option || !sized) return
    const request: DisposableRequest = { source: option.source, minutes, ...sized }
    const action: LaunchAction = view === "task" ? { action: "run", request, command: commandArgv(command) } : { action: "start", ...request }
    setBusy(true)
    setFailure(null)
    const answer = await launch(node, action)
    setBusy(false)
    if (isComputerRefusal(answer)) {
      if (open.current) setFailure(answer)
      else toast.error(sentence(answer.error))
      return
    }
    keepRecent(option.key)
    if (!answer) return
    const show = () => {
      if (view === "desktop") openDesktop(node, answer.name)
      else if (view === "terminal") void openTerminal(node, answer.name).then((refused) => refused && toast.error(refused))
      else showComputers()
    }
    if (open.current) {
      close()
      show()
    } else {
      toast.success(readyText(answer.name), { action: { label: OPEN_IT, onClick: show } })
    }
  }
  const empty = read && unavailable === null && sources.length === 0
  return (
    <Sheet open onOpenChange={(next) => { if (!next) close() }}>
      <SheetContent onCloseAutoFocus={returnFocus} className="gap-0 pt-[env(safe-area-inset-top)] data-[side=right]:w-full data-[side=right]:sm:max-w-lg" data-testid="disposable-sheet">
        <form onSubmit={(event) => void submit(event)} noValidate className="flex min-h-0 flex-1 flex-col">
          <SheetHeader className="border-b">
            <SheetTitle>{START_DISPOSABLE}</SheetTitle>
            <SheetDescription>{START_DISPOSABLE_DETAIL}</SheetDescription>
          </SheetHeader>
          <SheetBody className="flex flex-col gap-4 py-4">
            <MachineSelect machines={machines} node={node} pick={(machine) => { setPicked(machine); setChosen(null); setTyped(null) }} disabled={busy} testId="disposable-machine" />
            {unavailable && <Notice tone="warning" data-testid="disposable-unavailable">{unavailable}</Notice>}
            {!read && unavailable === null && <p role="status" className="text-sm text-muted-foreground">{READING_SOURCES}</p>}
            {empty && <Notice tone="warning" data-testid="disposable-no-source">{NO_DISPOSABLE_SOURCE}</Notice>}
            {option && unavailable === null && (
              <>
                <SourceSelect sources={sources} value={option.key} choose={choose} disabled={busy} />
                <ViewChoice view={view} choose={setAsked} desktop={option.desktop} disabled={busy} />
                {view === "task" && (
                  <Field id={`${id}-command`} label={COMMAND} hint={COMMAND_HINT} problem={null}>
                    <Textarea id={`${id}-command`} value={command} disabled={busy} rows={2} autoCapitalize="none" spellCheck={false} aria-describedby={`${id}-command-hint`} onChange={(event) => setCommand(event.target.value)} className="min-h-11 font-mono" data-testid="disposable-command" />
                  </Field>
                )}
                <div className="flex flex-col gap-1 text-sm">
                  <span className="font-medium">{NETWORK}</span>
                  <span className="flex items-start gap-2 rounded-lg border p-2.5" data-testid="disposable-network">
                    <WifiOffIcon aria-hidden className="mt-0.5 size-4 shrink-0" />
                    <span className="flex min-w-0 flex-col gap-0.5">
                      <span className="font-medium">{OFFLINE}</span>
                      <span className="text-xs text-muted-foreground">{OFFLINE_DETAIL}</span>
                    </span>
                  </span>
                </div>
                <div className="flex flex-col gap-1 text-sm">
                  <span id={`${id}-ends`} className="font-medium">{view === "task" ? AT_THE_LATEST : ENDS_AFTER}</span>
                  <Select value={String(minutes)} disabled={busy} onValueChange={(value) => setMinutes(Number(value))}>
                    <SelectTrigger aria-labelledby={`${id}-ends`} aria-describedby={`${id}-ends-hint`} className="w-full pointer-coarse:min-h-11" data-testid="disposable-lifetime"><SelectValue /></SelectTrigger>
                    <SelectContent>
                      {LIFETIMES.map((value) => <SelectItem key={value} value={String(value)} className="pointer-coarse:min-h-11">{lifetimeText(value)}</SelectItem>)}
                    </SelectContent>
                  </Select>
                  <span id={`${id}-ends-hint`} className="text-xs text-muted-foreground">{endsHint(deadline)}</span>
                </div>
                <Collapsible>
                  <CollapsibleTrigger className="group flex min-h-8 w-full items-center gap-1 rounded-md text-left text-sm focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11" data-testid="disposable-size">
                    <ChevronDownIcon aria-hidden className="size-4 shrink-0 transition-transform group-data-[state=open]:rotate-180 motion-reduce:transition-none" />
                    <span className="font-medium">{SIZE}</span>
                    <span className="min-w-0 truncate text-muted-foreground">{sized ? sizeText(sized) : ""}</span>
                  </CollapsibleTrigger>
                  <CollapsibleContent className="pt-2">
                    {size && <SizeFields draft={size} change={setTyped} disabled={busy} />}
                  </CollapsibleContent>
                </Collapsible>
              </>
            )}
            {busy && <p role="status" className="text-xs text-muted-foreground">{KEEPS_STARTING}</p>}
            {failure && <Notice tone="danger" role="alert" data-testid="disposable-failed"><ServerText message={sentence(failure.error)} /></Notice>}
          </SheetBody>
          <SheetFooter className="border-t bg-muted/50 pb-[max(1rem,env(safe-area-inset-bottom))]">
            {option && unavailable === null && <p className="text-xs" data-testid="disposable-summary">{disposableSummary(view, deadline)}</p>}
            <div className="grid grid-cols-2 gap-2 sm:flex sm:justify-end">
              <Button type="button" variant="outline" className="pointer-coarse:min-h-11" onClick={close}>{CANCEL}</Button>
              <Button type="submit" disabled={!ready} aria-busy={busy} className="pointer-coarse:min-h-11" data-testid="disposable-start">
                {busy ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : <TimerIcon aria-hidden />}
                {busy ? STARTING : START_DISPOSABLE}
              </Button>
            </div>
          </SheetFooter>
        </form>
      </SheetContent>
    </Sheet>
  )
}
