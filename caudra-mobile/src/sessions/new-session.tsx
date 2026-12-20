import type { LucideIcon } from "lucide-react-native"
import { useCallback, useContext, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react"
import { ActivityIndicator, ScrollView, Text, TextInput, View, type TextInputInstance } from "react-native"
import { useSafeAreaInsets } from "react-native-safe-area-context"
import { router, useFocusEffect } from "expo-router"
import { useShallow } from "zustand/react/shallow"

import type { StartMode } from "@/acp/wire"
import { UNTITLED } from "@/center/model"
import { modelGroups, type ModelCatalog } from "@/composer/catalog"
import { EMPTY_DRAFT, hasPrompt, type Draft } from "@/composer/draft"
import { expandedText } from "@/composer/pastes"
import { CHOOSE_MODEL, modelDetail, NO_MATCHING_MODELS, SEARCH_MODELS } from "@/controls/model"
import { createHandoffs, HANDOFF_BUSY, HANDOFF_CHANGED, HANDOFF_DONE, type HandoffOutcome, type HandoffSource } from "@/dispatch/handoff"
import { DISCLOSURE, INCOGNITO, UNAVAILABLE, useIncognito, useIncognitoAvailable } from "@/incognito"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { linkedPlace } from "@/navigation/prompt-link"
import { NO_PROJECTS, type Project, type Worktree } from "@/projects/api"
import { MADE_BY, makerOf, worktreeOutline } from "@/projects/forest"
import { attentionLabel, sessionAttention, sessionMode } from "@/sessions/organization"
import { placeOptions } from "@/sessions/place"
import { DEFAULT_MODE_NOTE, placeRefusal, preparePlace, START_FAILED, START_MODES, startModels, startSession, UncertainCreation, useStartMode, type FreshWorktree } from "@/sessions/start"
import { newSessionRefusal, projectsOf, remoteMachines, StoreContext, useApp, type AppStore, type TargetRef } from "@/store"
import { shortRef } from "@/workbench/compare"
import { BottomSheet, OptionRow, SheetTitle } from "~/asks/controls"
import { useHandoff } from "~/dispatch/use-handoff"
import { SHARE_SOURCE } from "~/intents/shared-draft"
import { useLeaveScreen } from "~/navigation/leave-screen"
import { queueHref } from "~/navigation/routes"
import { useIncognitoTarget } from "~/sessions/incognito"
import { DETAILS, WorktreeSheet } from "~/sessions/worktree-sheet"
import { Button } from "~/ui/button"
import { ChoiceRow } from "~/ui/choice-row"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { Notice } from "~/ui/notice"
import { useServerName } from "~/servers/use-server-name"

export const NEW_SESSION = "New session"
export const OPEN_INCOGNITO = "Open Incognito chats"
export const DEFAULT_MODEL = "Default"
export const START = "Start and send"
export const OPEN_CHAT = "Open chat"
const STARTING = "Starting…"
const CREATING = "Creating worktree…"
const NEW_WORKTREE = "New worktree"
const MACHINE = "Machine"
const PROJECT = "Project"
const WORKTREE = "Worktree"
const MODEL = "Model"
const MODE = "Mode"
const MESSAGE = "Message"
const DETACHED = "Detached HEAD"
const MAIN_CHECKOUT = "Main checkout"
const ROOT = "root:"
const PART_SEPARATOR = ", "
/** A worktree's indent by how many linked worktrees it sits under, the deepest lining up with the last. */
const INDENTS = ["", "ml-4", "ml-8", "ml-12"]
export const PROJECT_QUEUE = "Project queue"
const DRAFT_NOTE = "You can edit and send this draft in the chat."
export const CHECKOUT_GONE = "This checkout is no longer on that machine."
const MACHINE_GONE = "This machine is unavailable. Choose another machine."
const PROJECT_GONE = "This project is unavailable. Choose another project."
const CHECKOUT_CHANGED = "The checkout changed. Choose a worktree again."
const NO_PROVIDER = "Connect a model provider on the server first."
const MODEL_GONE = "This model is no longer available. Choose another model."
export const HANDOFF_INTERRUPTED = "The session didn’t start. Check the destination and try again."
const TRY_AGAIN = "Try again"
const CHOOSE_ONE = "Choose one"
const LOADING = "Loading…"
const FOOTER_GAP_PX = 12
const HANDOFF_NOTES: Partial<Record<HandoffOutcome["kind"], string>> = { busy: HANDOFF_BUSY, done: HANDOFF_DONE, interrupted: HANDOFF_INTERRUPTED }

type Picking = "machine" | "project" | "worktree" | "model" | "mode" | "details"

const handoffs = new WeakMap<AppStore, ReturnType<typeof createHandoffs>>()

/** A directory a session may start in: a project's root, or a root the machine shares. */
interface Place {
  key: string
  label: string
  cwd: string
  project?: Project
}

function Pick({ kind, title, icon, value, open, onPress, children, disabled }: { kind: Picking; title: string; icon: LucideIcon; value: string; open: boolean; onPress: () => void; children: ReactNode; disabled: boolean }) {
  return <>
    <IconButton testID={`pick-${kind}`} label={`${title}: ${value}`} icon={icon} chipLabel={value} chevron onPress={onPress} disabled={disabled} />
    {open && <BottomSheet testID={`${kind}-sheet`} visible onClose={onPress} header={<SheetTitle icon={icon}>{title}</SheetTitle>}>
      <View accessibilityRole="radiogroup" accessibilityLabel={title}>{children}</View>
    </BottomSheet>}
  </>
}

/** The models a session may start on, the server's default first. */
function ModelSheet({ catalog, model, defaultName, onPick, onClose }: { catalog: ModelCatalog; model: string | undefined; defaultName: string | undefined; onPick: (model: string | undefined) => void; onClose: () => void }) {
  const [search, setSearch] = useState("")
  const groups = modelGroups(catalog, search)
  return (
    <BottomSheet testID="model-sheet" visible onClose={onClose} header={<>
      <SheetTitle>{CHOOSE_MODEL}</SheetTitle>
      <TextInput placeholderTextColorClassName="accent-muted-foreground" accessibilityLabel={SEARCH_MODELS} placeholder={`${SEARCH_MODELS}…`} value={search} onChangeText={setSearch}
        className="min-h-11 rounded-md border border-border px-3 py-2 text-base text-foreground" />
    </>}>
      {search === "" && <OptionRow testID="model-default" label={DEFAULT_MODEL} description={defaultName} picked={model === undefined} many={false} onPress={() => onPick(undefined)} />}
      {groups.map((group) => (
        <View key={group.name} accessibilityRole="radiogroup" accessibilityLabel={group.name} className="gap-1">
          <Text accessibilityRole="header" className="py-1 text-xs font-medium text-muted-foreground">{group.name}</Text>
          {group.models.map((candidate) => (
            <OptionRow key={candidate.id} testID={`model-${candidate.id}`} label={candidate.name} description={modelDetail(candidate)} picked={model === candidate.id} many={false} onPress={() => onPick(candidate.id)} />
          ))}
        </View>
      ))}
      {groups.length === 0 && <Text className="text-sm text-muted-foreground">{NO_MATCHING_MODELS}</Text>}
    </BottomSheet>
  )
}

/** The session that added `worktree`, and what it does now. */
function Maker({ worktree }: { worktree: Worktree }) {
  const maker = makerOf(worktree)
  const pill = useApp((state) => (maker === undefined ? null : sessionAttention(state, maker.id)))
  const mode = useApp((state) => (maker === undefined ? "build" : sessionMode(state, maker.id)))
  if (maker === undefined) return null
  return (
    <Text testID={`worktree-maker-${worktree.id}`} numberOfLines={1} className="text-xs text-muted-foreground">
      {[`${MADE_BY} ${maker.title || UNTITLED}`, pill && attentionLabel(pill, mode)].filter(Boolean).join(PART_SEPARATOR)}
    </Text>
  )
}

export interface NewSessionStart {
  draft: Draft
  node?: NodeId
  project?: string
  projectId?: string
  checkout?: string
  /** A board card or an issue to start from, whose checkout is offered first. */
  handoff?: HandoffSource
  fresh?: boolean
  /** Opened for what another app shared: it offers the project the last share's new session
   * started in first, and the session it starts leads the next share. */
  share?: true
}

const BLANK_START: NewSessionStart = { draft: EMPTY_DRAFT }

function HandedOver({ handoff, edited, card }: { handoff: ReturnType<typeof useHandoff>; edited: boolean; card: boolean }) {
  const { shown, error, changed } = handoff
  return (
    <View className="gap-2">
      {changed && <Notice testID="handoff-changed" tone="warning" text={HANDOFF_CHANGED} />}
      {shown !== null ? (
        <View testID="handoff-draft" className="gap-1">
          <Text className="text-sm font-medium text-muted-foreground">{`${card ? "From board" : "Issue"} · ${shown.title}`}</Text>
          {changed && edited && <Text selectable className="text-sm text-foreground">{shown.text}</Text>}
        </View>
      ) : error === null ? (
        <ActivityIndicator testID="handoff-loading" />
      ) : null}
      {error !== null && <Notice testID="handoff-error" tone="danger" text={error}
        action={<Button testID="handoff-retry" icon={icons.retry} label={TRY_AGAIN} onPress={handoff.retry} />} />}
    </View>
  )
}

/** Keeps `session`, which a share started, as where the next share goes, and `root` as the project
 * the next share's new session starts in. */
function rememberShare(store: AppStore, session: TargetRef, root: string) {
  const state = store.getState()
  state.rememberTarget(SHARE_SOURCE, session)
  state.rememberProject({ node: session.node, root })
}

type OpenIncognito = (id: string) => void

function OpenChats({ open }: { open: OpenIncognito }) {
  const ids = useIncognito(useShallow(chats => Object.keys(chats)))
  if (!ids.length) return null
  return <View className="gap-2">
    <Text className="text-sm font-medium text-muted-foreground">{OPEN_INCOGNITO}</Text>
    {ids.map((id, index) => <ResumeChat key={id} id={id} number={index + 1} open={open} />)}
  </View>
}

function ResumeChat({ id, number, open }: { id: string; number: number; open: OpenIncognito }) {
  const chat = useIncognito(chats => chats[id])
  const target = useIncognitoTarget(chat)
  if (!chat) return null
  const status = chat.permissions.length ? "Needs permission" : chat.running ? "Running" : undefined
  const label = [`${INCOGNITO} ${number}`, target, status].filter(Boolean).join(PART_SEPARATOR)
  return <Button testID="resume-incognito" label={label} onPress={() => open(id)} />
}

export function NewSession({ start: opening = BLANK_START, onIncognito }: { start?: NewSessionStart; onIncognito?: OpenIncognito }) {
  const store = useContext(StoreContext)!
  const online = useApp((state) => state.connection === "online")
  const refreshNodes = useApp((state) => state.refreshNodes)
  const refreshProjects = useApp((state) => state.refreshProjects)
  const refreshModels = useApp((state) => state.refreshModels)
  const remotes = useApp(useShallow(remoteMachines))
  const serverName = useServerName()
  const [source] = useState(opening.handoff)
  const handoff = useHandoff(source)
  const pinned = source?.kind === "card"
  const prompt = useRef<TextInputInstance>(null)
  const [edited, edit] = useState<string>()
  const [initial] = useState(() => expandedText(opening.draft).text)
  const text = edited ?? (source ? handoff.shown?.text ?? "" : initial)
  const draftOnly = source ? !pinned : opening.share || hasPrompt(opening.draft)
  const sends = !draftOnly && text.trim() !== ""
  const lastShare = useApp((state) => (opening.share ? state.lastProject : null))
  const initialNode = source?.place.node ?? opening.node ?? lastShare?.node ?? SELF_NODE
  const [node, setNode] = useState<NodeId>(initialNode)
  const machine = remotes.find((remote) => remote.id === node)
  const missingMachine = node !== SELF_NODE && machine === undefined
  const refusal = machine ? newSessionRefusal(machine) : missingMachine ? MACHINE_GONE : null
  const { projects, roots } = placeOptions(machine, useApp((state) => projectsOf(state, node)))
  const places: Place[] = [
    ...(projects ?? []).map((project) => ({ key: project.id, label: project.name, cwd: project.root, project })),
    ...roots.map((root) => ({ key: `${ROOT}${root}`, label: root, cwd: root })),
  ]
  const [chosenPlace, setPlace] = useState(opening.projectId)
  const handed = source?.place.node === node ? projects?.find(project => project.worktrees?.some(tree => tree.id === source.place.worktree)) : undefined
  const hint = node === initialNode ? opening.project ?? lastShare?.root : undefined
  const preferred = chosenPlace ?? handed?.id ?? linkedPlace(projects ?? [], hint)?.id
  const selected = preferred !== undefined ? places.find(candidate => candidate.key === preferred)
    : hint !== undefined ? places.find(candidate => candidate.cwd === hint) : places[0]
  const place = pinned && selected?.key !== handed?.id ? undefined : selected
  const [created, setCreated] = useState<string>()
  const missingProject = !pinned && (chosenPlace !== undefined || hint !== undefined) && !place && projects !== undefined
  const worktrees = place?.project?.worktrees ?? []
  const [chosenWorktree, setWorktree] = useState(source?.place.worktree ?? opening.checkout)
  const worktree = worktrees.find((tree) => created !== undefined ? tree.root === created : chosenWorktree === undefined ? tree.main : tree.id === chosenWorktree)
  const cwd = place && (created ?? worktree?.root ?? (chosenWorktree === undefined ? place.cwd : undefined))
  const checkoutGone = chosenWorktree !== undefined && worktree === undefined && projects !== undefined && (!created || !place)
  const [fresh, setFresh] = useState<FreshWorktree | null | undefined>(opening.fresh ? undefined : null)
  const choice = worktree && !worktree.folder && place?.project ? { project: place.key, source: worktree.id, expected_branch: worktree.branch } : undefined
  const stale = fresh && (fresh.source !== choice?.source || fresh.project !== choice.project || fresh.expected_branch !== choice.expected_branch)
  const [uncertain, setUncertain] = useState(false)
  const noProvider = useApp(state => node === SELF_NODE && state.modelSetup?.ready === false)
  const catalog = useApp((state) => startModels(state, node))
  const [model, setModel] = useState<string>()
  const modelGone = model !== undefined && !catalog?.models.some(candidate => candidate.id === model)
  const [mode, setMode] = useState<StartMode>()
  const defaultMode = useStartMode(node, cwd)
  const shownMode = START_MODES.find(candidate => candidate.value === (mode ?? defaultMode))
  const [progress, setProgress] = useState<string>()
  const busy = progress !== undefined
  const [error, setError] = useState<string | null>(null)
  const [note, setNote] = useState<string | null>(null)
  const [picking, setPicking] = useState<Picking | null>(null)
  const insets = useSafeAreaInsets()
  const starting = useRef(false)
  const mounted = useRef(false)
  const generation = useRef(0)
  const leave = useLeaveScreen()
  const reachable = online && refusal === null
  const chats = useApp(state => state.incognito)
  const available = useIncognitoAvailable(onIncognito && reachable ? node : undefined)

  useFocusEffect(useCallback(() => () => { generation.current += 1 }, []))

  useLayoutEffect(() => {
    if (text && edited === undefined) prompt.current?.setSelection?.(0, 0)
  }, [text, edited])

  if (place && chosenPlace === undefined) setPlace(place.key)
  if (worktree && chosenWorktree === undefined) setWorktree(worktree.id)
  if (fresh === undefined && choice) setFresh(choice)

  useEffect(() => {
    mounted.current = true
    const unsubscribe = store.subscribe((state, previous) => {
      if (state.connection !== previous.connection) generation.current += 1
    })
    return () => {
      mounted.current = false
      unsubscribe()
    }
  }, [store])

  useEffect(() => {
    if (!online) return
    void refreshNodes()
    void refreshProjects()
    void store.getState().refreshSetup()
  }, [store, online, refreshNodes, refreshProjects])

  useEffect(() => {
    if (reachable) void refreshModels({ node })
  }, [reachable, node, refreshModels])

  function choose(nextNode: NodeId, project?: string, checkout?: string) {
    if (node !== nextNode) {
      setModel(undefined)
      setMode(undefined)
    }
    setNode(nextNode)
    setPlace(project)
    setWorktree(checkout)
    setCreated(undefined)
    setFresh(null)
    setUncertain(false)
    setError(null)
    setNote(null)
    setPicking(null)
  }

  const toggle = (kind: Picking) => setPicking(picking === kind ? null : kind)
  const ready = reachable && cwd !== undefined && !busy && !uncertain && fresh !== undefined && !stale && !noProvider && !modelGone
    && (source === undefined || (handoff.shown !== null && handoff.error === null))

  async function start() {
    if (!ready || !place || starting.current) return
    starting.current = true
    setProgress(STARTING)
    setError(null)
    setNote(null)
    const attempt = generation.current
    const proceed = () => {
      const state = store.getState()
      const current = projectsOf(state, node)?.find(item => item.id === place.key)
      if (pinned && !current?.worktrees?.some(tree => tree.id === source.place.worktree)) return false
      if (place.project && current?.root !== place.cwd) return false
      if (worktree && !current?.worktrees?.some(tree => tree.id === worktree.id && tree.root === cwd)) return false
      return mounted.current && generation.current === attempt && state.connection === "online" && placeRefusal(state, node) === null
        && !(node === SELF_NODE && state.modelSetup?.ready === false)
        && (model === undefined || startModels(state, node)?.models.some(item => item.id === model) === true)
    }
    let destination = { node, cwd }
    const prepare = fresh ? async () => {
      setProgress(CREATING)
      destination = await preparePlace(store, destination, fresh)
      setCreated(destination.cwd)
      setFresh(null)
      setProgress(STARTING)
    } : undefined
    const startHere = () => {
      if (!proceed()) throw new Error(HANDOFF_INTERRUPTED)
      return startSession(store, destination, { model, mode, placement: "route", text, attachments: source ? [] : opening.draft.attachments, sends, proceed })
    }
    try {
      if (source === undefined) {
        if (prepare) await prepare()
        const session = await startHere()
        if (opening.share) rememberShare(store, { id: session, title: NEW_SESSION, ...destination }, place.cwd)
        if (mounted.current) leave()
      } else if (handoff.shown !== null) {
        const startHandoff = handoffs.get(store) ?? createHandoffs()
        handoffs.set(store, startHandoff)
        const outcome = await startHandoff(source, handoff.shown, {
          read: handoff.read,
          proceed,
          prepare,
          start: startHere,
          started: (session) => {
            if (source.kind === "card") store.getState().owesCardLink({ worktree: source.place, card: source.card }, session)
          },
        })
        if (outcome.kind === "changed") handoff.showChanged(outcome.current)
        else if (outcome.kind === "started") {
          if (mounted.current) leave()
        } else setNote(HANDOFF_NOTES[outcome.kind] ?? null)
      }
    } catch (failure) {
      if (failure instanceof UncertainCreation) setUncertain(true)
      setError(failure instanceof Error ? failure.message : START_FAILED)
    } finally {
      starting.current = false
      setProgress(undefined)
    }
  }

  const defaultName = catalog?.models.find((candidate) => candidate.id === catalog.defaultModel)?.name
  const chosenModel = catalog?.models.find((candidate) => candidate.id === model)?.name
  const modelLabel = chosenModel ?? defaultName ?? DEFAULT_MODEL
  const loadingPlaces = projects === undefined && roots.length === 0
  return (
    <View className="flex-1">
      <ScrollView testID="new-session-form" className="flex-1" contentContainerClassName="gap-3 p-4" keyboardShouldPersistTaps="handled">
        <TextInput ref={prompt} testID="new-session-draft" accessibilityLabel={MESSAGE} placeholder="Ask Caudra" placeholderTextColorClassName="accent-muted-foreground"
          multiline textAlignVertical="top" value={text} onChangeText={edit} editable={!busy && (!source || handoff.shown !== null)}
          className="min-h-32 max-h-60 rounded-xl border border-border px-3 py-2.5 text-base leading-6 text-foreground focus:border-primary" />
        {!source && opening.draft.attachments.map(item => <Text key={item.id} className="text-sm text-muted-foreground">{item.name}</Text>)}
        {draftOnly && <Text className="text-sm text-muted-foreground">{DRAFT_NOTE}</Text>}
        {source && <HandedOver handoff={handoff} edited={edited !== undefined} card={pinned} />}
        {pinned && <Text className="text-sm text-muted-foreground">{[machine?.label ?? serverName, place?.label].filter(Boolean).join(" · ")}</Text>}
        <View className="flex-row flex-wrap items-center gap-2">
          {(remotes.length > 0 || missingMachine) && !pinned && (
            <Pick kind="machine" title={MACHINE} icon={icons.server} value={missingMachine ? CHOOSE_ONE : machine?.label ?? serverName} disabled={busy} open={picking === "machine"} onPress={() => toggle("machine")}>
              <ChoiceRow testID="machine-self" label={serverName} selected={node === SELF_NODE} onPress={() => choose(SELF_NODE)} />
              {remotes.map((remote) => {
                const why = newSessionRefusal(remote)
                return <ChoiceRow key={remote.id} testID={`machine-${remote.id}`} label={remote.label} detail={why ?? undefined} selected={node === remote.id}
                  disabled={why !== null} onPress={() => choose(remote.id)} />
              })}
            </Pick>
          )}
          {refusal === null && !pinned && (
            <Pick kind="project" title={PROJECT} icon={icons.folder} value={place?.label ?? (loadingPlaces ? LOADING : places.length ? CHOOSE_ONE : NO_PROJECTS)} disabled={busy || places.length === 0}
              open={picking === "project"} onPress={() => toggle("project")}>
              {places.map((candidate) => (
                <ChoiceRow key={candidate.key} testID={`place-${candidate.key}`} label={candidate.label} detail={candidate.project === undefined ? undefined : candidate.cwd}
                  selected={candidate.key === place?.key} onPress={() => choose(node, candidate.key)} />
              ))}
            </Pick>
          )}
          {worktrees.length > 0 && !worktree?.folder && place?.project !== undefined && (
            <Pick kind="worktree" title={WORKTREE} icon={icons.changes} value={worktree === undefined ? created ?? CHOOSE_ONE : (worktree.branch ?? DETACHED)} disabled={busy}
              open={picking === "worktree"} onPress={() => toggle("worktree")}>
              {worktreeOutline(place.project).map(({ worktree: tree, depth }) => (
                <View key={tree.id} className={INDENTS[Math.min(depth, INDENTS.length - 1)]}>
                  <ChoiceRow testID={`worktree-${tree.id}`} label={tree.branch ?? DETACHED} detail={tree.main ? MAIN_CHECKOUT : tree.root} selected={tree.id === worktree?.id}
                    onPress={() => choose(node, place.key, tree.id)}>
                    <Maker worktree={tree} />
                  </ChoiceRow>
                </View>
              ))}
            </Pick>
          )}
          {catalog !== null && <IconButton testID="pick-model" icon={icons.model} label={`${MODEL}: ${modelLabel}`} chipLabel={modelLabel} chevron disabled={busy} onPress={() => setPicking("model")} />}
          {shownMode && (
            <Pick kind="mode" title={MODE} icon={icons[shownMode.value]} value={shownMode.name} disabled={busy} open={picking === "mode"} onPress={() => toggle("mode")}>
              {START_MODES.map((candidate) => (
                <ChoiceRow key={candidate.value} testID={`mode-${candidate.value}`} label={candidate.value === defaultMode ? `${candidate.name} · ${DEFAULT_MODE_NOTE}` : candidate.name}
                  detail={candidate.description} selected={candidate.value === shownMode.value} onPress={() => { setMode(candidate.value); setPicking(null) }} />
              ))}
            </Pick>
          )}
        </View>
        {choice && <View className="flex-row flex-wrap items-center gap-2">
          <IconButton testID="new-worktree" icon={fresh ? icons.check : icons.add} label={NEW_WORKTREE} chipLabel={NEW_WORKTREE}
            selected={!!fresh} disabled={busy || uncertain} onPress={() => { setFresh(fresh ? null : choice); setError(null) }} />
          {fresh && <Button testID="pick-details" tone="ghost" icon={icons.controls} label={DETAILS} disabled={busy || uncertain} onPress={() => setPicking("details")} />}
        </View>}
        {fresh && <Text testID="fresh-destination" className="text-sm text-foreground">
          {`${fresh.branch?.trim() || NEW_WORKTREE} · from ${fresh.base ? shortRef(fresh.base) : fresh.expected_branch ?? DETACHED}`}
        </Text>}
        {created && <Text selectable testID="created-destination" className="text-sm text-foreground">{created}</Text>}
        {refusal !== null && <Notice testID="new-session-refusal" tone="danger" text={refusal} />}
        {refusal === null && missingProject && <Notice testID="project-gone" tone="danger" text={PROJECT_GONE} />}
        {refusal === null && !missingProject && checkoutGone && <Notice testID="checkout-gone" tone="danger" text={CHECKOUT_GONE} />}
        {stale && choice && <Notice testID="checkout-changed" tone="warning" text={CHECKOUT_CHANGED} />}
        {noProvider && <Notice testID="no-provider" tone="warning" text={NO_PROVIDER}
          action={<Button label={TRY_AGAIN} icon={icons.retry} onPress={() => void store.getState().refreshSetup()} />} />}
        {modelGone && <Notice testID="model-gone" tone="warning" text={MODEL_GONE}
          action={<Button label={DEFAULT_MODEL} onPress={() => setModel(undefined)} />} />}
        {error !== null && <Notice testID="new-session-error" tone="danger" text={error} />}
        {note !== null && <Notice testID="handoff-note" text={note} />}
        {onIncognito && <>
          <Button testID="start-incognito" icon={icons.incognito} label={INCOGNITO} disabled={!ready || !available || !!fresh} onPress={() => {
            if (ready && available && !fresh && !starting.current && cwd !== undefined) onIncognito(chats.start({ node, cwd, model, text, sends }))
          }} />
          {available !== null && <Text className="text-sm text-muted-foreground">{available ? DISCLOSURE : UNAVAILABLE}</Text>}
          <OpenChats open={onIncognito} />
        </>}
        {worktree && !worktree.folder && !source && <View className="flex-row">
          <Button testID="open-queue" tone="ghost" icon={icons.board} label={PROJECT_QUEUE} disabled={busy}
            onPress={() => router.push(queueHref({ node, worktree: worktree.id }))} />
        </View>}
      </ScrollView>
      <View className="border-t border-border bg-background px-4 pt-3" style={{ paddingBottom: insets.bottom + FOOTER_GAP_PX }}>
        <Button testID="start-session" tone="primary" icon={sends ? icons.send : icons.newSession} label={progress ?? (sends ? START : OPEN_CHAT)} busy={busy} disabled={!ready && !busy} onPress={() => void start()} />
      </View>
      {picking === "details" && fresh && <WorktreeSheet node={node} fresh={fresh} change={setFresh} close={() => setPicking(null)} />}
      {picking === "model" && catalog !== null && (
        <ModelSheet catalog={catalog} model={model} defaultName={defaultName} onClose={() => setPicking(null)}
          onPick={(chosen) => {
            setModel(chosen)
            setPicking(null)
          }} />
      )}
    </View>
  )
}
