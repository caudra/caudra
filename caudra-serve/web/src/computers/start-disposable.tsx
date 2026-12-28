import { useEffect, useId, useRef, useState, type FormEvent } from "react"
import { ChevronDownIcon, LoaderCircleIcon, TimerIcon } from "lucide-react"
import { toast } from "sonner"

import { ADMIN_UNSUPPORTED, ALLOW_ADMIN, adminSupported, versionAdminText } from "@/computers/admin"
import type { ComputerRefusal, DisposableRequest, DisposableSource, LaunchAction } from "@/computers/api"
import { OFFLINE_POLICY, widens, type FirewallPolicy, type PresetRef } from "@/computers/firewall"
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
  NO_DISPOSABLE_SOURCE,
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
import { dropShortcut, keepShortcut, readShortcuts, SHORTCUT_GONE, SHORTCUT_NOT_KEPT, shortcutSaved, type LaunchShortcut } from "@/computers/shortcuts"
import { DATA_MOVES, readyBuild, RUN_HERE, RUN_IN_DISPOSABLE_DETAIL } from "@/computers/sessions"
import { sizeValue } from "@/computers/size"
import { CURRENT, readyText, templatesOf } from "@/computers/templates"
import { useNodeBuilds } from "@/headless/use-computer-node"
import { useWatchTemplates } from "@/headless/use-computers"
import { useNodeFirewalls } from "@/headless/use-firewalls"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { isComputerRefusal, machineLabel, nodeComputers, useApp } from "@/store"
import { ServerText } from "#web/components/server-text"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "#web/components/ui/collapsible"
import { Select, SelectContent, SelectGroup, SelectItem, SelectLabel, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Sheet, SheetBody, SheetContent, SheetDescription, SheetFooter, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { Textarea } from "#web/components/ui/textarea"
import { Field } from "#web/env/env-sections"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { useClock } from "#web/hooks/use-now"
import { useNewHome } from "#web/spaces/page-scope"
import { useNewComputer, useOpenComputerDesktop, useOpenComputerTerminal, useShowComputers } from "./address"
import { RestrictAdminField } from "./admin-access"
import { CANCEL, MachineSelect, NEW_COMPUTER } from "./create-dialog"
import { LaunchNetwork, SaveShortcut, ShortcutPicker } from "./launch-network"
import { MemoryNotice, sentence } from "./parts"
import { BuildStatus } from "./sessions-section"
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

function RunCaudraField({ checked, change, disabled }: { checked: boolean; change: (checked: boolean) => void; disabled: boolean }) {
  const id = useId()
  return (
    <label className="flex min-h-9 items-start gap-2 text-sm pointer-coarse:min-h-11">
      <Checkbox className="mt-0.5" checked={checked} disabled={disabled} onCheckedChange={(next) => change(next === true)} aria-describedby={`${id}-hint`} data-testid="disposable-caudra" />
      <span className="flex min-w-0 flex-col gap-0.5">
        <span className="font-medium">{RUN_HERE}</span>
        <span id={`${id}-hint`} className="text-xs text-muted-foreground">{RUN_IN_DISPOSABLE_DETAIL}{checked && ` ${DATA_MOVES}`}</span>
      </span>
    </label>
  )
}

/** Starts a fresh disposable computer on one of `machines`: from a template version or an image, opening its desktop or a
 * terminal once ready or running one command until it exits, offline unless the person allows more, and deleted after the
 * chosen lifetime. */
export function StartDisposableSheet({ machines, start, close }: { machines: NodeId[]; start?: DisposableStart; close: () => void }) {
  const id = useId()
  const returnFocus = useFocusReturn(true)
  const [picked, setPicked] = useState(start?.node ?? machines[0]!)
  const node = machines.includes(picked) ? picked : machines[0]!
  const home = useNewHome({ node })
  const { sources, read } = useSources(node)
  const unavailable = useUnavailable(node)
  const launch = useApp((state) => state.launchComputer)
  const launchWithCaudra = useApp((state) => state.launchWithCaudra)
  const openDesktop = useOpenComputerDesktop()
  const openTerminal = useOpenComputerTerminal()
  const newComputer = useNewComputer()
  const showComputers = useShowComputers()
  const restricts = useApp((state) => adminSupported(nodeComputers(state, node).templates))
  const [restricted, setRestricted] = useState(false)
  const [chosen, setChosen] = useState<string | null>(start?.source ?? null)
  const option = chosen === null ? sources.find((candidate) => candidate.key === recentSource()) ?? sources[0] : sources.find((candidate) => candidate.key === chosen)
  useEffect(() => {
    if (read && chosen === null && option) setChosen(option.key)
  }, [read, chosen, option?.key])
  const [asked, setAsked] = useState<LaunchView>("desktop")
  const view = asked === "desktop" && !option?.desktop ? "terminal" : asked
  const [command, setCommand] = useState("")
  const [asksCaudra, setAsksCaudra] = useState(false)
  const offersCaudra = node === SELF_NODE && view !== "task"
  const caudra = offersCaudra && asksCaudra
  const builds = useNodeBuilds(node, caudra)
  const archive = builds.builds && readyBuild(builds.builds, null)
  const [minutes, setMinutes] = useState<number>(DEFAULT_LIFETIME)
  const [typed, setTyped] = useState<SizeDraft | null>(null)
  const size = typed ?? (option ? typedSize(option.size) : null)
  const network = useNodeFirewalls(node)
  const firewalls = !network.error && network.catalog?.state === "ready"
  const [chosenPolicy, setChosenPolicy] = useState<FirewallPolicy>(OFFLINE_POLICY)
  const [presets, setPresets] = useState<PresetRef[]>([])
  const policy = firewalls ? chosenPolicy : OFFLINE_POLICY
  const [consentedFor, setConsentedFor] = useState<string | null>(null)
  const setPolicy = (policy: FirewallPolicy, refs: PresetRef[] = []) => {
    setConsentedFor(null)
    setPresets(refs)
    setChosenPolicy(policy)
  }
  const review = JSON.stringify([node, option?.key, view, minutes, policy, presets, view === "task" ? command : null])
  const consented = consentedFor === review
  const [shortcuts, setShortcuts] = useState(() => readShortcuts(localStorage))
  const [shortcut, setShortcut] = useState<LaunchShortcut | null>(null)
  const gone = picked !== node || (shortcut !== null && shortcut.node !== node) || (read && chosen !== null && !option)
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
  const fromImage = option?.source.kind === "image"
  const admin = restricts && fromImage && restricted ? { admin: "restricted" as const } : {}
  const needsFirewall = !firewalls && chosenPolicy.mode !== "offline"
  const needsAdmin = read && !restricts && fromImage && restricted
  const ready = read && !busy && unavailable === null && !gone && !home.gone && !needsFirewall && !needsAdmin && option !== undefined && sized !== null && (view !== "task" || command.trim() !== "") && (!caudra || archive !== null) && (consented || !widens(OFFLINE_POLICY, policy))
  const choose = (key: string) => {
    setPicked(node)
    setConsentedFor(null)
    setChosen(key)
    setTyped(null)
    setShortcut(null)
  }
  const pick = (next: LaunchShortcut | null) => {
    setConsentedFor(null)
    setShortcut(next)
    if (!next) return
    if (machines.includes(next.node)) setPicked(next.node)
    setChosen(next.source)
    setAsked(next.view)
    setMinutes(LIFETIMES.some((value) => value === next.minutes) ? next.minutes : DEFAULT_LIFETIME)
    setTyped(typedSize(next))
    setRestricted(next.admin === "restricted")
    setPolicy(next.firewall, next.presets)
  }
  const keep = (name: string) => {
    if (!option || !sized || view === "task") return
    try {
      setShortcuts(keepShortcut(localStorage, { name, node, source: option.key, view, minutes, ...sized, firewall: policy, presets, ...admin }))
      toast.success(shortcutSaved(name))
    } catch {
      toast.error(SHORTCUT_NOT_KEPT)
    }
  }
  const remove = (name: string) => {
    try {
      setShortcuts(dropShortcut(localStorage, name))
      setShortcut(null)
    } catch {
      toast.error(SHORTCUT_NOT_KEPT)
    }
  }
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (!ready || !option || !sized) return
    const source: DisposableSource = option.source.kind === "image" ? { ...option.source, ...admin } : option.source
    const request: DisposableRequest = { source, minutes, space: home.space, ...sized, ...(firewalls && { firewall: policy }) }
    const action: LaunchAction = view === "task" ? { action: "run", request, command: commandArgv(command) } : { action: "start", ...request }
    setBusy(true)
    setFailure(null)
    const answer = caudra && archive ? await launchWithCaudra(request, archive) : await launch(node, action)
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
            <SheetTitle>{home.title(START_DISPOSABLE)}</SheetTitle>
            <SheetDescription>{START_DISPOSABLE_DETAIL}</SheetDescription>
          </SheetHeader>
          <SheetBody className="flex flex-col gap-4 py-4">
            {home.field}
            <MachineSelect machines={machines} node={node} pick={(machine) => { setPicked(machine); setChosen(null); setTyped(null); setShortcut(null) }} disabled={busy} testId="disposable-machine" />
            <ShortcutPicker shortcuts={shortcuts} chosen={shortcut?.name ?? null} pick={pick} remove={remove} disabled={busy} />
            {gone && <Notice tone="warning" data-testid="disposable-shortcut-gone">{SHORTCUT_GONE}</Notice>}
            {unavailable && <Notice tone="warning" data-testid="disposable-unavailable">{unavailable}</Notice>}
            {!read && unavailable === null && <p role="status" className="text-sm text-muted-foreground">{READING_SOURCES}</p>}
            {empty && <Notice tone="warning" action={<Button type="button" size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => newComputer(node)} data-testid="disposable-no-source-create">{NEW_COMPUTER}</Button>} data-testid="disposable-no-source">{NO_DISPOSABLE_SOURCE}</Notice>}
            {sources.length > 0 && unavailable === null && <SourceSelect sources={sources} value={gone ? "" : option?.key ?? ""} choose={choose} disabled={busy} />}
            {option && unavailable === null && !gone && (
              <>
                <ViewChoice view={view} choose={setAsked} desktop={option.desktop} disabled={busy} />
                {restricts && fromImage && <RestrictAdminField checked={restricted} change={setRestricted} disabled={busy} testId="disposable-restrict-admin" />}
                {needsAdmin && (
                  <Notice tone="warning" action={<Button type="button" variant="outline" disabled={busy} onClick={() => setRestricted(false)} data-testid="disposable-allow-admin">{ALLOW_ADMIN}</Button>} data-testid="disposable-admin-unsupported">{ADMIN_UNSUPPORTED}</Notice>
                )}
                {restricts && option.admin !== null && <p className="text-xs text-muted-foreground" data-testid="disposable-version-admin">{versionAdminText(option.admin)}</p>}
                {view === "task" && (
                  <Field id={`${id}-command`} label={COMMAND} hint={COMMAND_HINT} problem={null}>
                    <Textarea id={`${id}-command`} value={command} disabled={busy} rows={2} autoCapitalize="none" spellCheck={false} aria-describedby={`${id}-command-hint`} onChange={(event) => setCommand(event.target.value)} className="min-h-11 font-mono" data-testid="disposable-command" />
                  </Field>
                )}
                {offersCaudra && <RunCaudraField checked={asksCaudra} change={setAsksCaudra} disabled={busy} />}
                {caudra && <BuildStatus node={node} view={builds} />}
                {needsFirewall ? (
                  <Notice tone="warning" action={<Button type="button" variant="outline" disabled={busy} onClick={() => setPolicy(OFFLINE_POLICY)}>Use Offline</Button>}>This machine has not confirmed support for the selected firewall.</Notice>
                ) : <LaunchNetwork key={shortcut?.name ?? node} node={node} policy={policy} presets={presets} choose={setPolicy} consented={consented} consent={(given) => setConsentedFor(given ? review : null)} firewalls={firewalls} disabled={busy} />}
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
                <MemoryNotice recommendedMib={option.recommendedMemoryMib} memoryMib={size && sizeValue("memory_mib", size.memory)} />
                <SaveShortcut save={keep} disabled={busy || view === "task" || sized === null} />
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
