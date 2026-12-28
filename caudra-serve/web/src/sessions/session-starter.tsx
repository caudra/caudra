import { lazy, Suspense, useContext, useEffect, useId, useRef, useState, type Ref } from "react"
import { ArrowUpIcon, CheckIcon, ChevronDownIcon, FolderIcon, GitBranchPlusIcon, KanbanIcon, LoaderCircleIcon, MessageSquarePlusIcon } from "lucide-react"
import { useShallow } from "zustand/react/shallow"

import { activeTab, scopeKey, type CenterTab, type ChatPlacement } from "@/center/model"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { Label } from "#web/components/ui/label"
import { Switch } from "#web/components/ui/switch"
import { Textarea } from "#web/components/ui/textarea"
import type { StartMode } from "@/acp/wire"
import { EffortChoice, ModeChoice, ModelChoice } from "#web/composer/pickers"
import { useCoarsePointer } from "#web/hooks/use-mobile"
import { HubLoginDialog } from "#web/hub-provider-accounts/login-dialog"
import { DISCLOSURE, INCOGNITO, UNAVAILABLE, useIncognitoAvailable } from "@/incognito"
import { MachineMark } from "#web/nodes/machine-mark"
import { WorktreeSettings } from "#web/sessions/worktree-settings"
import { SpaceChoice, spacesFor } from "#web/sessions/space-choice"
import { SELF_NODE } from "@/lib/node"
import { checkoutAt, placeLabel } from "@/projects/api"
import { defaultPlace, type SessionPlace } from "@/sessions/place"
import { placeRefusal, preparePlace, START_FAILED, startModels, startSession, UncertainCreation, useStartMode, type FreshWorktree } from "@/sessions/start"
import { GENERAL, type SpaceId } from "@/spaces/api"
import { homeAt, openingSpace } from "@/spaces/place"
import { askedSpace } from "@/spaces/scope"
import { machineLabel, projectsOf, StoreContext, useApp, type CardLaunch } from "@/store"

const PlacePicker = lazy(() => import("#web/sessions/place-picker"))
export const CHOOSE_PLACE = "Choose a place"
export const START_INCOGNITO = "Start incognito chat"
export const WORKTREE_NAME = "Worktree name"
export const PROJECT_MOVED = "Worktree created, but its project is in another space now. Start again to open the chat there."

export default function SessionStarter({
  place, placement = "tab", initialText = "", card, sends = true, autoFocus = false, offersIncognito = false, promptRef, complete, onBusyChange,
}: {
  place?: Partial<SessionPlace>
  placement?: ChatPlacement
  initialText?: string
  card?: CardLaunch
  sends?: boolean
  autoFocus?: boolean
  offersIncognito?: boolean
  promptRef?: Ref<HTMLTextAreaElement>
  complete?: (session: string) => void
  onBusyChange?: (busy: boolean) => void
}) {
  const store = useContext(StoreContext)!
  const coarse = useCoarsePointer()
  const [chosen, setChosen] = useState<SessionPlace | null>(null)
  const scope = useApp(state => state.space ?? scopeKey(state.group))
  const [previousScope, setPreviousScope] = useState(scope)
  const target = useApp(useShallow(state => chosen ?? defaultPlace(state, place)))
  const node = target?.node ?? place?.node ?? SELF_NODE
  const projects = useApp(state => projectsOf(state, node))
  const listed = useApp(state => state.projectTree !== null || state.projectsError !== null)
  const machine = useApp(state => machineLabel(state, node))
  const refusal = useApp(state => placeRefusal(state, node))
  const online = useApp(state => state.connection === "online")
  const setup = useApp(state => state.modelSetup)
  const missing = node === SELF_NODE && setup?.ready === false
  const catalog = useApp(state => startModels(state, node))
  const [model, setModel] = useState<string>()
  const selectedModel = catalog?.models.find(item => item.id === (model ?? catalog.defaultModel))
  const missingModel = model !== undefined && !selectedModel
  const [effort, setEffort] = useState<{ model: string; value: string }>()
  if (effort && (effort.model !== selectedModel?.id || !selectedModel.efforts.includes(effort.value))) setEffort(undefined)
  const [mode, setMode] = useState<StartMode>()
  const defaultMode = useStartMode(node, target?.cwd)
  const [text, setText] = useState(initialText)
  const [incognito, setIncognito] = useState(false)
  const incognitoId = useId()
  const available = useIncognitoAvailable(offersIncognito && online && !refusal ? target?.node : undefined)
  const [phase, setPhase] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [uncertain, setUncertain] = useState(false)
  const [choosing, setChoosing] = useState<"inline" | "explicit" | "closed" | null>(null)
  const [fresh, setFresh] = useState<FreshWorktree | null | undefined>(card?.fresh ? undefined : null)
  const placeChip = useRef<HTMLButtonElement>(null)
  const starting = useRef(false)
  const mounted = useRef(false)
  const busy = phase !== null
  const at = target && checkoutAt(target.cwd, projects ?? [])
  const tree = at?.worktree
  const spaces = useApp(state => state.spaces)
  const [spaceChosen, setSpaceChosen] = useState<SpaceId | null>(null)
  const opening = useApp(state => target ? openingSpace(state, node, target.cwd) : undefined)
  const mayOpenIn = target && projects ? spacesFor(spaces, at?.project) : []
  const opensIn = mayOpenIn.find(space => space === spaceChosen) ?? null
  const pinned = card && projects?.find(project => project.worktrees?.some(item => item.id === card.origin.worktree.worktree))
  const wrongProject = card && (!pinned || pinned.id !== at?.project.id || node !== card.origin.worktree.node || !tree)
  const source = at && tree && !tree.folder ? { source: tree.id, project: at.project.id, expected_branch: tree.branch } : undefined
  if (previousScope !== scope) {
    setPreviousScope(scope)
    setSpaceChosen(null)
    if (!place && !text && !busy && !fresh && !error) {
      setChosen(null)
      setModel(undefined)
      setEffort(undefined)
      setMode(undefined)
    }
  } else if (!chosen && target) setChosen(target)
  if (fresh === undefined && source) setFresh(source)
  const stale = fresh && (fresh.source !== source?.source || fresh.expected_branch !== source.expected_branch || fresh.project !== source.project)
  const naming = fresh ? fresh.project : null
  if (choosing === null && listed && target === null) setChoosing("inline")
  const picking = choosing === "inline" || choosing === "explicit"
  const ready = online && !busy && target && !wrongProject && !refusal && !missing && !missingModel && !uncertain && !stale && fresh !== undefined
    && (!incognito || (offersIncognito && !card && !fresh && available === true))
  const offersEffort = !incognito || (available === true && store.getState().incognito.takesOptions(node))
  const sending = sends && text.trim() !== ""
  const ActionIcon = sending ? ArrowUpIcon : MessageSquarePlusIcon

  useEffect(() => {
    mounted.current = true
    const { refreshSetup } = store.getState()
    void refreshSetup()
    window.addEventListener("focus", refreshSetup)
    return () => {
      mounted.current = false
      window.removeEventListener("focus", refreshSetup)
    }
  }, [store])
  useEffect(() => {
    if (online && !refusal) void store.getState().refreshModels({ node })
  }, [store, online, refusal, node])
  useEffect(() => {
    if (!naming) return
    let current = true
    store.getState().suggestWorktreeName(node, naming).then(
      branch => {
        if (current) setFresh(request => request && request.project === naming && request.branch === undefined ? { ...request, branch } : request)
      },
      () => undefined,
    )
    return () => { current = false }
  }, [store, node, naming])

  function closePicker() {
    setChoosing("closed")
    placeChip.current?.focus()
  }
  function pick(picked: SessionPlace) {
    if (picked.node !== node) {
      setModel(undefined)
      setEffort(undefined)
      setMode(undefined)
    }
    setChosen(picked)
    setSpaceChosen(null)
    setFresh(null)
    setUncertain(false)
    setError(null)
    closePicker()
  }
  async function submit() {
    if (!ready || !target || starting.current) return
    const asked = opensIn ?? askedSpace(store.getState(), node, target.cwd)
    if (incognito) {
      const state = store.getState()
      const id = state.incognito.start({ node, cwd: target.cwd, space: asked ?? undefined, model, effort: effort?.value, text, sends })
      const tab: CenterTab = { kind: "incognito", id }
      setText("")
      setIncognito(false)
      setModel(undefined)
      setEffort(undefined)
      setMode(undefined)
      setChoosing("closed")
      if (typeof placement === "object" && "bind" in placement) state.bindOrOpenCenterTab(placement.bind, tab)
      else state.openCenterTab(tab, { focus: true })
      return
    }
    starting.current = true
    onBusyChange?.(true)
    setChoosing("closed")
    setError(null)
    let interrupted = false
    const tab = typeof placement === "object" && "bind" in placement ? placement.bind : undefined
    let replacement: string | undefined
    const unsubscribe = store.subscribe(({ connection, center }, previous) => {
      if (connection !== "online") interrupted = true
      if (center !== previous.center && activeTab(center) !== activeTab(previous.center)) {
        const next = center.tabs[activeTab(center)]
        if (!replacement && next?.kind === "chat" && (!tab || !center.tabs[tab])) replacement = next.session
        else interrupted = true
      }
    })
    const proceed = (session?: string) => !interrupted && (replacement === undefined ? mounted.current : session === replacement && (!!tab || mounted.current))
    try {
      let destination = target
      if (fresh) {
        const home = () => homeAt(store.getState(), node, target.cwd) ?? GENERAL
        const before = home()
        setPhase("Creating worktree…")
        destination = await preparePlace(store, target, fresh)
        setChosen(destination)
        setFresh(null)
        if (!proceed()) throw new Error("Worktree created. Start again to open the chat here.")
        if (asked === null && home() !== before) throw new Error(PROJECT_MOVED)
        if (node === SELF_NODE && store.getState().modelSetup?.ready === false) return
        const latest = startModels(store.getState(), node)
        const current = latest?.models.find(item => item.id === (model ?? latest.defaultModel))
        if (model && !current) return
        if (effort && (effort.model !== current?.id || !current.efforts.includes(effort.value))) throw new Error("The model changed. Check the effort before starting.")
      }
      setPhase("Starting…")
      const session = await startSession(store, destination, { placement, model, mode, space: asked, effort: effort?.value, text, sends, proceed })
      if (session === null) return
      setText("")
      setEffort(undefined)
      complete?.(session)
    } catch (failure) {
      setUncertain(failure instanceof UncertainCreation)
      setError(failure instanceof Error ? failure.message : START_FAILED)
    } finally {
      unsubscribe()
      starting.current = false
      setPhase(null)
      onBusyChange?.(false)
    }
  }
  return (
    <div data-testid="new-session-flow" className="@container grid min-w-0 gap-2">
      {card && <div className="flex min-w-0 items-center gap-2 text-sm text-muted-foreground">
        <KanbanIcon aria-hidden className="size-4 shrink-0" /><span className="truncate">From board · {card.title}</span>
      </div>}
      <form className="min-w-0 rounded-2xl border border-input bg-card p-2 text-card-foreground shadow-sm has-[textarea:focus]:border-ring has-[textarea:focus]:ring-3 has-[textarea:focus]:ring-ring/30"
        onSubmit={event => { event.preventDefault(); void submit() }}>
        <Textarea ref={promptRef} aria-label="First prompt" data-testid="starter-prompt" autoFocus={autoFocus}
          autoComplete={incognito ? "off" : undefined} spellCheck={incognito ? false : undefined}
          className="max-h-[min(18rem,32dvh)] min-h-20 resize-none rounded-none border-0 px-2 py-1.5 text-base leading-6 shadow-none focus-visible:ring-0 md:text-base dark:bg-transparent"
          placeholder="What would you like to work on?" value={text} readOnly={busy}
          onChange={event => setText(event.target.value)}
          onKeyDown={event => {
            if (coarse || event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing) return
            event.preventDefault()
            void submit()
          }} />
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          {defaultMode && !incognito && <ModeChoice value={mode ?? defaultMode} fallback={defaultMode} disabled={busy || !target} choose={setMode} />}
          {catalog && catalog.models.length > 0 && <ModelChoice target={{ node }} catalog={catalog} value={model ?? catalog.defaultModel}
            disabled={busy || !target} starter choose={setModel} />}
          {offersEffort && selectedModel && selectedModel.efforts.length > 0 && <EffortChoice efforts={selectedModel.efforts} value={effort?.value} fallback={selectedModel.defaultEffort}
            disabled={busy || !target} choose={value => setEffort(value === undefined ? undefined : { model: selectedModel.id, value })} />}
          <Button type="submit" className="ml-auto rounded-xl px-3 pointer-coarse:min-h-11" disabled={!ready} data-testid="new-session" aria-live="polite">
            {busy ? <LoaderCircleIcon aria-hidden className="motion-safe:animate-spin" /> : <ActionIcon aria-hidden />}
            {phase ?? (incognito ? START_INCOGNITO : sending ? "Start and send" : "Start session")}
          </Button>
        </div>
      </form>
      <div className="flex min-w-0 flex-wrap items-center gap-1 text-sm">
        {spaces && mayOpenIn.length > 0 && <SpaceChoice view={spaces} options={mayOpenIn} value={opensIn ?? opening ?? GENERAL} disabled={busy} choose={setSpaceChosen} />}
        <Button type="button" variant="ghost" size="sm" className="min-w-0 max-w-full gap-1.5 text-muted-foreground pointer-coarse:min-h-11"
          aria-expanded={picking} aria-busy={target === null && !listed} data-testid="place-chip" ref={placeChip}
          title={target?.cwd} disabled={busy || (!!card && !pinned)} onClick={() => setChoosing(picking ? "closed" : "explicit")}>
          <FolderIcon aria-hidden /><span className="truncate">{target ? placeLabel(target.cwd, projects ?? []) : CHOOSE_PLACE}</span>
          {target && machine && <><MachineMark node={node} /><span className="truncate">{machine}</span></>}
          <ChevronDownIcon aria-hidden />
        </Button>
        {source && <Button type="button" variant={fresh ? "secondary" : "ghost"} size="sm" aria-pressed={!!fresh}
          className="gap-1.5 text-muted-foreground aria-pressed:text-foreground pointer-coarse:min-h-11" disabled={busy || uncertain || incognito}
          onClick={() => { setFresh(fresh ? null : source); setChoosing("closed"); setError(null) }}>
          {fresh ? <CheckIcon aria-hidden /> : <GitBranchPlusIcon aria-hidden />}New worktree
        </Button>}
        {fresh && !stale && <Input aria-label={WORKTREE_NAME} data-testid="worktree-name" value={fresh.branch ?? ""} placeholder="Automatic"
          autoCapitalize="none" autoCorrect="off" spellCheck={false} disabled={busy || uncertain}
          className="h-8 min-w-28 flex-1 basis-28 text-sm md:text-sm pointer-coarse:min-h-11"
          onChange={event => { setFresh({ ...fresh, branch: event.target.value }); setError(null) }}
          onKeyDown={event => {
            if (event.key !== "Enter" || event.nativeEvent.isComposing) return
            event.preventDefault()
            void submit()
          }} />}
        {fresh && !stale && <WorktreeSettings node={node} request={fresh} update={request => { setFresh(request); setError(null) }} disabled={busy || uncertain} />}
        {offersIncognito && <div className="flex items-center gap-2 px-2 pointer-coarse:min-h-11">
          <Switch id={incognitoId} checked={incognito} data-testid="incognito-switch" aria-busy={available === null}
            disabled={busy || !!fresh || (!incognito && available !== true)} onCheckedChange={on => {
              if (!on) setText("")
              setIncognito(on)
              setError(null)
            }} />
          <Label htmlFor={incognitoId}>{INCOGNITO}</Label>
        </div>}
      </div>
      {available === false && <p className="text-sm text-muted-foreground" data-testid="incognito-unavailable">{UNAVAILABLE}</p>}
      {incognito && <p className="text-xs text-muted-foreground" data-testid="incognito-disclosure">{DISCLOSURE}</p>}
      {picking && (!card || pinned) && <Suspense fallback={<p role="status">Loading places…</p>}>
        <PlacePicker place={target} pinned={pinned} pick={pick} close={closePicker} focus={choosing === "explicit"} existingOnly={incognito} />
      </Suspense>}
      {refusal && <p role="alert" className="text-sm text-destructive" data-testid="machine-refusal">{refusal}</p>}
      {(stale || (wrongProject && projects)) && <p role="alert" className="text-sm text-destructive">The checkout changed. Choose where to start again.</p>}
      {error && <p role="alert" className="break-words text-sm text-destructive">{error}</p>}
      {missingModel && <p role="alert" className="text-sm text-destructive">This model is no longer available. <Button type="button" variant="link" disabled={busy} onClick={() => setModel(undefined)}>Use default</Button></p>}
      {missing && <div className="flex flex-wrap items-center gap-x-2 text-sm text-muted-foreground" data-testid="provider-notice">
        {setup.provider ? `Sign in to ${setup.provider} to start a session.` : "Connect a model provider to start a session."}
        <HubLoginDialog trigger={<Button type="button" size="sm" variant="link" className="px-0 pointer-coarse:min-h-11">Connect</Button>} />
      </div>}
    </div>
  )
}
