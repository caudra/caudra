import type { LucideIcon } from "lucide-react-native"
import { useContext, useEffect, useRef, useState, type ReactNode } from "react"
import { ActivityIndicator, Pressable, ScrollView, Text, TextInput, View } from "react-native"
import { useSafeAreaInsets } from "react-native-safe-area-context"
import { router } from "expo-router"
import { useShallow } from "zustand/react/shallow"

import { UNTITLED } from "@/center/model"
import { modelGroups, type ModelCatalog } from "@/composer/catalog"
import { EMPTY_DRAFT, hasPrompt, type Draft } from "@/composer/draft"
import { expandedText } from "@/composer/pastes"
import { CHOOSE_MODEL, modelDetail, NO_MATCHING_MODELS, SEARCH_MODELS } from "@/controls/model"
import { createHandoffs, HANDOFF_BUSY, HANDOFF_CHANGED, HANDOFF_DONE, type HandoffOutcome, type HandoffSource } from "@/dispatch/handoff"
import { INCOGNITO, UNAVAILABLE, useIncognito, useIncognitoAvailable } from "@/incognito"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { linkedPlace } from "@/navigation/prompt-link"
import { NO_PROJECTS, type Project, type Worktree } from "@/projects/api"
import { MADE_BY, makerOf, worktreeOutline } from "@/projects/forest"
import { attentionLabel, sessionAttention, sessionMode } from "@/sessions/organization"
import { placeOptions } from "@/sessions/place"
import { START_FAILED, startModels, startSession } from "@/sessions/start"
import { newSessionRefusal, projectsOf, remoteMachines, StoreContext, useApp, type AppStore, type TargetRef } from "@/store"
import { BottomSheet, OptionRow, SheetTitle } from "~/asks/controls"
import { useHandoff } from "~/dispatch/use-handoff"
import { SHARE_SOURCE } from "~/intents/shared-draft"
import { useLeaveScreen } from "~/navigation/leave-screen"
import { queueHref } from "~/navigation/routes"
import { useIncognitoTarget } from "~/sessions/incognito"
import { Button } from "~/ui/button"
import { ChoiceRow } from "~/ui/choice-row"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"
import { Notice } from "~/ui/notice"
import { useServerName } from "~/servers/use-server-name"

export const NEW_SESSION = "New session"
export const OPEN_INCOGNITO = "Open Incognito chats"
export const DEFAULT_MODEL = "Default"
export const START = "Start session"
const MACHINE = "Machine"
const PROJECT = "Project"
const WORKTREE = "Worktree"
const MODEL = "Model"
const MESSAGE = "Message"
const DETACHED = "Detached HEAD"
const MAIN_CHECKOUT = "Main checkout"
const ROOT = "root:"
const PART_SEPARATOR = ", "
/** A worktree's indent by how many linked worktrees it sits under, the deepest lining up with the last. */
const INDENTS = ["", "ml-4", "ml-8", "ml-12"]
export const PROJECT_QUEUE = "Project queue"
export const HANDOFF_NOTE = "It waits unsent in the new chat's composer, where you can edit it."
export const CHECKOUT_GONE = "This checkout is no longer on that machine."
const MACHINE_GONE = "This machine is unavailable. Choose another machine."
const PROJECT_GONE = "This project is unavailable. Choose another project."
export const HANDOFF_INTERRUPTED = "The connection dropped before the session started. Start again."
const TRY_AGAIN = "Try again"
const CHOOSE_ONE = "Choose one"
const LOADING = "Loading…"
const FOOTER_GAP_PX = 12
const HANDOFF_NOTES: Partial<Record<HandoffOutcome["kind"], string>> = { busy: HANDOFF_BUSY, done: HANDOFF_DONE, interrupted: HANDOFF_INTERRUPTED }

type Picking = "machine" | "project" | "worktree" | "model"


/** Each card or issue starts one session per app run, whichever screen starts it. */
const startHandoff = createHandoffs()

/** A directory a session may start in: a project's root, or a root the machine shares. */
interface Place {
  key: string
  label: string
  cwd: string
  project?: Project
}

function Section({ title, icon, children }: { title: string; icon: LucideIcon; children: ReactNode }) {
  return (
    <View className="gap-2">
      <View className="flex-row items-center gap-2">
        <Icon icon={icon} size="sm" className="text-muted-foreground" />
        <Text accessibilityRole="header" className="text-sm font-medium text-muted-foreground">{title}</Text>
      </View>
      {children}
    </View>
  )
}

/** One thing the session starts with, named with its current choice. Tapping
 * it lists the choices under it, or opens a sheet where `open` is absent. */
function Pick({ kind, title, icon, value, open, loading = false, onPress, children }: { kind: Picking; title: string; icon: LucideIcon; value: string; open?: boolean; loading?: boolean; onPress: () => void; children?: ReactNode }) {
  const chevron = open === undefined ? icons.forward : open ? icons.up : icons.down
  return (
    <View>
      <Pressable testID={`pick-${kind}`} accessibilityRole="button" accessibilityLabel={`${title}: ${value}`} accessibilityState={{ expanded: open }} onPress={onPress}
        className="min-h-14 flex-row items-center gap-3 rounded-md px-1 py-1 active:bg-accent">
        <Icon icon={icon} className="text-muted-foreground" />
        <View className="min-w-0 flex-1">
          <Text className="text-xs text-muted-foreground">{title}</Text>
          <Text numberOfLines={1} className="text-foreground">{value}</Text>
        </View>
        {loading ? <ActivityIndicator testID={`${kind}-loading`} /> : <Icon icon={chevron} size="sm" className="text-muted-foreground" />}
      </Pressable>
      {open && <View accessibilityRole="radiogroup" accessibilityLabel={title} className="pb-2 pl-8">{children}</View>}
    </View>
  )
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

/** What a new session starts with: a draft that waits in its composer, and the machine and project to offer first. */
export interface NewSessionStart {
  draft: Draft
  node?: NodeId
  project?: string
  projectId?: string
  checkout?: string
  /** A board card or an issue to start from, whose checkout is offered first. */
  handoff?: HandoffSource
  /** Opened for what another app shared: it offers the project the last share's new session
   * started in first, and the session it starts leads the next share. */
  share?: true
}

const BLANK_START: NewSessionStart = { draft: EMPTY_DRAFT }

/** What waits for the new chat's composer, so the user knows it goes along. */
function Carried({ draft }: { draft: Draft }) {
  if (!hasPrompt(draft)) return null
  return (
    <Section title={MESSAGE} icon={icons.guide}>
      <View testID="new-session-draft" className="gap-1 rounded-md border border-border px-3 py-2">
        {draft.text !== "" && (
          <Text numberOfLines={4} className="text-foreground">
            {expandedText(draft).text}
          </Text>
        )}
        {draft.attachments.map((item) => (
          <Text key={item.id} numberOfLines={1} className="text-sm text-muted-foreground">
            {item.name}
          </Text>
        ))}
      </View>
    </Section>
  )
}

/** What a handed over card or issue asks, as read now, and why it cannot be read. */
function HandedOver({ handoff }: { handoff: ReturnType<typeof useHandoff> }) {
  const { shown, error, changed } = handoff
  return (
    <Section title={MESSAGE} icon={icons.guide}>
      {changed && <Notice testID="handoff-changed" tone="warning" text={HANDOFF_CHANGED} />}
      {shown !== null ? (
        <View testID="handoff-draft" className="gap-1 rounded-md border border-border px-3 py-2">
          <Text className="font-medium text-foreground">{shown.title}</Text>
          <Text selectable className="text-sm text-foreground">
            {shown.text}
          </Text>
        </View>
      ) : error === null ? (
        <ActivityIndicator testID="handoff-loading" />
      ) : null}
      {error !== null && <Notice testID="handoff-error" tone="danger" text={error}
        action={<Button testID="handoff-retry" icon={icons.retry} label={TRY_AGAIN} onPress={handoff.retry} />} />}
      <Text className="text-xs text-muted-foreground">{HANDOFF_NOTE}</Text>
    </Section>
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
  return <Section title={OPEN_INCOGNITO} icon={icons.incognito}>
    {ids.map((id, index) => <ResumeChat key={id} id={id} number={index + 1} open={open} />)}
  </Section>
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
  const lastShare = useApp((state) => (opening.share ? state.lastProject : null))
  const [chosenNode, setNode] = useState<NodeId>(source?.place.node ?? opening.node ?? lastShare?.node ?? SELF_NODE)
  const node = chosenNode === lastShare?.node && !remotes.some((remote) => remote.id === chosenNode) ? SELF_NODE : chosenNode
  const machine = remotes.find((remote) => remote.id === node)
  const missingMachine = node !== SELF_NODE && machine === undefined
  const refusal = machine ? newSessionRefusal(machine) : missingMachine ? MACHINE_GONE : null
  const { projects, roots } = placeOptions(machine, useApp((state) => projectsOf(state, node)))
  const places: Place[] = [
    ...(projects ?? []).map((project) => ({ key: project.id, label: project.name, cwd: project.root, project })),
    ...roots.map((root) => ({ key: `${ROOT}${root}`, label: root, cwd: root })),
  ]
  const [chosenPlace, setPlace] = useState(opening.projectId)
  const handed = projects?.find((project) => project.worktrees?.some((tree) => tree.id === source?.place.worktree))
  const linked = handed ?? linkedPlace(projects ?? [], opening.project ?? lastShare?.root)
  const place = pinned
    ? places.find((candidate) => candidate.key === handed?.id)
    : chosenPlace !== undefined ? places.find((candidate) => candidate.key === chosenPlace)
    : places.find((candidate) => candidate.key === linked?.id) ?? places[0]
  const missingProject = !pinned && chosenPlace !== undefined && !place && projects !== undefined
  const worktrees = place?.project?.worktrees ?? []
  const [chosenWorktree, setWorktree] = useState(source?.place.worktree ?? opening.checkout)
  const worktree = worktrees.find((tree) => chosenWorktree === undefined ? tree.main : tree.id === chosenWorktree)
  const cwd = worktree?.root ?? (chosenWorktree === undefined ? place?.cwd : undefined)
  const checkoutGone = chosenWorktree !== undefined && worktree === undefined && projects !== undefined
  const catalog = useApp((state) => startModels(state, node))
  const [model, setModel] = useState<string>()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [note, setNote] = useState<string | null>(null)
  const [picking, setPicking] = useState<Picking | null>(null)
  const insets = useSafeAreaInsets()
  const starting = useRef(false)
  const mounted = useRef(false)
  const connections = useRef(0)
  const leave = useLeaveScreen()
  const reachable = online && refusal === null
  const chats = useApp(state => state.incognito)
  const available = useIncognitoAvailable(onIncognito && reachable ? node : undefined)

  useEffect(() => {
    mounted.current = true
    const unsubscribe = store.subscribe((state, previous) => {
      if (state.connection !== previous.connection) connections.current += 1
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
  }, [online, refreshNodes, refreshProjects])

  useEffect(() => {
    if (reachable) void refreshModels({ node })
  }, [reachable, node, refreshModels])

  function chooseNode(chosen: NodeId) {
    setNode(chosen)
    setPlace(undefined)
    setWorktree(undefined)
    setModel(undefined)
    setError(null)
    setPicking(null)
  }

  const toggle = (kind: Picking) => setPicking(picking === kind ? null : kind)

  async function start() {
    if (!reachable || cwd === undefined || starting.current) return
    starting.current = true
    setBusy(true)
    setError(null)
    setNote(null)
    const startHere = (text: string, attachments = opening.draft.attachments) =>
      startSession(store, { node, cwd }, { model, placement: "route", text, attachments, sends: false })
    try {
      if (source === undefined) {
        const session = await startHere(expandedText(opening.draft).text)
        if (opening.share) rememberShare(store, { id: session, title: NEW_SESSION, node, cwd }, place?.cwd ?? cwd)
        leave()
      } else if (handoff.shown !== null) {
        const connection = connections.current
        const outcome = await startHandoff(source, handoff.shown, {
          read: handoff.read,
          proceed: () => mounted.current && connections.current === connection,
          start: (text) => startHere(text, []),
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
      setError(failure instanceof Error ? failure.message : START_FAILED)
    } finally {
      starting.current = false
      setBusy(false)
    }
  }

  const ready = reachable && cwd !== undefined && !busy && (source === undefined || handoff.shown !== null)
  const defaultName = catalog?.models.find((candidate) => candidate.id === catalog.defaultModel)?.name
  const chosenModel = catalog?.models.find((candidate) => candidate.id === model)?.name
  const loadingPlaces = projects === undefined && roots.length === 0
  return (
    <View className="flex-1">
      <ScrollView testID="new-session-form" className="flex-1" contentContainerClassName="gap-4 p-4" keyboardShouldPersistTaps="handled">
        {onIncognito && <OpenChats open={onIncognito} />}
        {source === undefined ? <Carried draft={opening.draft} /> : <HandedOver handoff={handoff} />}
        <View className="gap-1">
          {(remotes.length > 0 || missingMachine) && !pinned && (
            <Pick kind="machine" title={MACHINE} icon={icons.server} value={missingMachine ? CHOOSE_ONE : machine?.label ?? serverName} open={picking === "machine"} onPress={() => toggle("machine")}>
              <ChoiceRow testID="machine-self" label={serverName} selected={node === SELF_NODE} onPress={() => chooseNode(SELF_NODE)} />
              {remotes.map((remote) => {
                const why = newSessionRefusal(remote)
                return <ChoiceRow key={remote.id} testID={`machine-${remote.id}`} label={remote.label} detail={why ?? undefined} selected={node === remote.id}
                  disabled={why !== null} onPress={() => chooseNode(remote.id)} />
              })}
            </Pick>
          )}
          {refusal === null && !pinned && (
            <Pick kind="project" title={PROJECT} icon={icons.folder} value={place?.label ?? (loadingPlaces ? LOADING : places.length ? CHOOSE_ONE : NO_PROJECTS)} loading={loadingPlaces}
              open={picking === "project"} onPress={() => toggle("project")}>
              {places.map((candidate) => (
                <ChoiceRow key={candidate.key} testID={`place-${candidate.key}`} label={candidate.label} detail={candidate.project === undefined ? undefined : candidate.cwd}
                  selected={candidate.key === place?.key}
                  onPress={() => {
                    setPlace(candidate.key)
                    setWorktree(undefined)
                    setPicking(null)
                  }} />
              ))}
            </Pick>
          )}
          {(worktrees.length > 1 || (checkoutGone && worktrees.length > 0)) && place?.project !== undefined && (
            <Pick kind="worktree" title={WORKTREE} icon={icons.changes} value={worktree === undefined ? CHOOSE_ONE : (worktree.branch ?? DETACHED)}
              open={picking === "worktree"} onPress={() => toggle("worktree")}>
              {worktreeOutline(place.project).map(({ worktree: tree, depth }) => (
                <View key={tree.id} className={INDENTS[Math.min(depth, INDENTS.length - 1)]}>
                  <ChoiceRow testID={`worktree-${tree.id}`} label={tree.branch ?? DETACHED} detail={tree.main ? MAIN_CHECKOUT : tree.root} selected={tree.id === worktree?.id}
                    onPress={() => {
                      setWorktree(tree.id)
                      setPicking(null)
                    }}>
                    <Maker worktree={tree} />
                  </ChoiceRow>
                </View>
              ))}
            </Pick>
          )}
          {catalog !== null && (
            <Pick kind="model" title={MODEL} icon={icons.model} value={chosenModel ?? [DEFAULT_MODEL, defaultName].filter(Boolean).join(PART_SEPARATOR)} onPress={() => setPicking("model")} />
          )}
        </View>
        {worktree !== undefined && source === undefined && (
          <View className="flex-row">
            <Button testID="open-queue" icon={icons.board} label={PROJECT_QUEUE}
              onPress={() => router.push(queueHref({ node, worktree: worktree.id }))} />
          </View>
        )}
      </ScrollView>
      <View className="gap-2 border-t border-border bg-background px-4 pt-3" style={{ paddingBottom: insets.bottom + FOOTER_GAP_PX }}>
        {refusal !== null && <Notice testID="new-session-refusal" tone="danger" text={refusal} />}
        {refusal === null && missingProject && <Notice testID="project-gone" tone="danger" text={PROJECT_GONE} />}
        {refusal === null && !missingProject && checkoutGone && <Notice testID="checkout-gone" tone="danger" text={CHECKOUT_GONE} />}
        {error !== null && <Notice testID="new-session-error" tone="danger" text={error} />}
        {note !== null && <Notice testID="handoff-note" text={note} />}
        {onIncognito && <>
          {available === false && <Notice text={UNAVAILABLE} />}
          <Button testID="start-incognito" icon={icons.incognito} label={INCOGNITO} disabled={!ready || !available} onPress={() => {
            if (ready && available && cwd !== undefined) onIncognito(chats.start({ node, cwd, model }))
          }} />
        </>}
        <Button testID="start-session" tone="primary" icon={icons.newSession} label={START} busy={busy} disabled={!ready} onPress={() => void start()} />
      </View>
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
