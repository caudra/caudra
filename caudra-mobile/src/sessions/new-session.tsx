import { useContext, useEffect, useRef, useState, type ReactNode } from "react"
import { ActivityIndicator, Pressable, ScrollView, Text, View } from "react-native"
import { router } from "expo-router"
import { useShallow } from "zustand/react/shallow"

import { UNTITLED } from "@/center/model"
import { modelGroups } from "@/composer/catalog"
import { EMPTY_DRAFT, hasPrompt, type Draft } from "@/composer/draft"
import { expandedText } from "@/composer/pastes"
import { createHandoffs, HANDOFF_BUSY, HANDOFF_CHANGED, HANDOFF_DONE, type HandoffOutcome, type HandoffSource } from "@/dispatch/handoff"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { linkedPlace } from "@/navigation/prompt-link"
import type { NodeInstance } from "@/nodes/api"
import { soleInstance } from "@/nodes/routing"
import { NO_PROJECTS, type Project, type Worktree } from "@/projects/api"
import { MADE_BY, makerOf, worktreeOutline } from "@/projects/forest"
import { ATTENTION_LABELS, sessionAttention } from "@/sessions/organization"
import { placeOptions } from "@/sessions/place"
import { START_FAILED, startModels, startSession } from "@/sessions/start"
import { newSessionRefusal, projectsOf, remoteMachines, StoreContext, useApp } from "@/store"
import { useHandoff } from "~/dispatch/use-handoff"
import { useLeaveScreen } from "~/navigation/leave-screen"
import { queueHref } from "~/navigation/routes"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

export const NEW_SESSION = "New session"
export const THIS_MACHINE = "This machine"
export const DEFAULT_MODEL = "Default"
export const START = "Start session"
const MACHINE = "Machine"
const INSTANCE = "Instance"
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
export const HANDOFF_INTERRUPTED = "The connection dropped before the session started. Start again."
const TRY_AGAIN = "Try again"
const PROCESS_KINDS: Record<NodeInstance["process_kind"], string> = { tui: "Terminal UI", headless: "Headless", server: "Server" }
const HANDOFF_NOTES: Partial<Record<HandoffOutcome["kind"], string>> = { busy: HANDOFF_BUSY, done: HANDOFF_DONE, interrupted: HANDOFF_INTERRUPTED }

/** Each card or issue starts one session per app run, whichever screen starts it. */
const startHandoff = createHandoffs()

/** A directory a session may start in: a project's root, or a root the machine shares. */
interface Place {
  key: string
  label: string
  cwd: string
  project?: Project
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <View className="gap-2">
      <Text className="text-sm font-medium text-muted-foreground">{title}</Text>
      {children}
    </View>
  )
}

function Choice({ id, label, detail, selected, disabled = false, onPress, children }: { id: string; label: string; detail?: string; selected: boolean; disabled?: boolean; onPress: () => void; children?: ReactNode }) {
  return (
    <Pressable
      testID={id}
      accessibilityRole="radio"
      accessibilityState={{ selected, disabled }}
      disabled={disabled}
      onPress={onPress}
      className={`rounded-md border px-3 py-2 ${selected ? "border-primary bg-accent" : "border-border"} ${disabled ? "opacity-50" : ""}`}
    >
      <Text numberOfLines={1} className="text-foreground">
        {label}
      </Text>
      {detail !== undefined && (
        <Text numberOfLines={1} className="text-xs text-muted-foreground">
          {detail}
        </Text>
      )}
      {children}
    </Pressable>
  )
}

/** The session that added `worktree`, and what it does now. */
function Maker({ worktree }: { worktree: Worktree }) {
  const maker = makerOf(worktree)
  const pill = useApp((state) => (maker === undefined ? null : sessionAttention(state, maker.id)))
  if (maker === undefined) return null
  return (
    <Text testID={`worktree-maker-${worktree.id}`} numberOfLines={1} className="text-xs text-muted-foreground">
      {[`${MADE_BY} ${maker.title || UNTITLED}`, pill && ATTENTION_LABELS[pill]].filter(Boolean).join(PART_SEPARATOR)}
    </Text>
  )
}

/** What a new session starts with: a draft that waits in its composer, and the machine and project to offer first. */
export interface NewSessionStart {
  draft: Draft
  node?: NodeId
  project?: string
  /** A board card or an issue to start from, whose checkout is offered first. */
  handoff?: HandoffSource
}

const BLANK_START: NewSessionStart = { draft: EMPTY_DRAFT }

/** What waits for the new chat's composer, so the user knows it goes along. */
function Carried({ draft }: { draft: Draft }) {
  if (!hasPrompt(draft)) return null
  return (
    <Section title={MESSAGE}>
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
    <Section title={MESSAGE}>
      {changed && (
        <Text testID="handoff-changed" className="text-sm text-destructive">
          {HANDOFF_CHANGED}
        </Text>
      )}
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
      {error !== null && (
        <View className="flex-row items-center gap-3">
          <Text testID="handoff-error" className="flex-1 text-sm text-destructive">
            {error}
          </Text>
          <Pressable testID="handoff-retry" accessibilityRole="button" onPress={handoff.retry} className="rounded-md border border-border px-3 py-2">
            <Text className="text-foreground">{TRY_AGAIN}</Text>
          </Pressable>
        </View>
      )}
      <Text className="text-xs text-muted-foreground">{HANDOFF_NOTE}</Text>
    </Section>
  )
}

/** Picks a machine, a project, its worktree and a model, then starts a session there and leaves for its chat,
 * where `start`'s draft waits unsent. */
export function NewSession({ start: opening = BLANK_START }: { start?: NewSessionStart }) {
  const store = useContext(StoreContext)!
  const online = useApp((state) => state.connection === "online")
  const refreshNodes = useApp((state) => state.refreshNodes)
  const refreshProjects = useApp((state) => state.refreshProjects)
  const refreshModels = useApp((state) => state.refreshModels)
  const remotes = useApp(useShallow(remoteMachines))
  const [source] = useState(opening.handoff)
  const handoff = useHandoff(source)
  const pinned = source?.kind === "card"
  const [chosenNode, setNode] = useState<NodeId>(source?.place.node ?? opening.node ?? SELF_NODE)
  const node = chosenNode === SELF_NODE || chosenNode === source?.place.node || remotes.some((remote) => remote.id === chosenNode) ? chosenNode : SELF_NODE
  const machine = remotes.find((remote) => remote.id === node)
  const [chosenInstance, setInstance] = useState(source?.place.instance)
  const instance = chosenInstance ?? soleInstance(machine)?.instance
  const refusal = machine === undefined ? null : newSessionRefusal(machine, instance)
  const { needsInstance, projects, roots } = placeOptions(machine, instance, useApp((state) => projectsOf(state, node)))
  const places: Place[] = [
    ...(projects ?? []).map((project) => ({ key: project.id, label: project.name, cwd: project.root, project })),
    ...roots.map((root) => ({ key: `${ROOT}${root}`, label: root, cwd: root })),
  ]
  const [chosenPlace, setPlace] = useState<string>()
  const handed = projects?.find((project) => project.worktrees?.some((tree) => tree.id === source?.place.worktree))
  const linked = handed ?? linkedPlace(projects ?? [], opening.project)
  const place = pinned
    ? places.find((candidate) => candidate.key === handed?.id)
    : (places.find((candidate) => candidate.key === chosenPlace) ?? places.find((candidate) => candidate.key === linked?.id) ?? places[0])
  const worktrees = place?.project?.worktrees ?? []
  const [chosenWorktree, setWorktree] = useState(source?.place.worktree)
  const onSource = source !== undefined && chosenWorktree === source.place.worktree
  const worktree = worktrees.find((tree) => tree.id === chosenWorktree) ?? (onSource ? undefined : worktrees.find((tree) => tree.main))
  const cwd = onSource ? worktree?.root : (worktree?.root ?? place?.cwd)
  const checkoutGone = onSource && worktree === undefined && projects !== undefined
  const catalog = useApp((state) => startModels(state, node, instance))
  const [model, setModel] = useState<string>()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [note, setNote] = useState<string | null>(null)
  const starting = useRef(false)
  const mounted = useRef(false)
  const connections = useRef(0)
  const leave = useLeaveScreen()
  const reachable = online && refusal === null && !needsInstance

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
    if (reachable) void refreshModels(node, instance)
  }, [reachable, node, instance, refreshModels])

  function chooseNode(chosen: NodeId) {
    setNode(chosen)
    setInstance(undefined)
    setPlace(undefined)
    setWorktree(undefined)
    setModel(undefined)
    setError(null)
  }

  async function start() {
    if (cwd === undefined || starting.current) return
    starting.current = true
    setBusy(true)
    setError(null)
    setNote(null)
    const startHere = (text: string, attachments = opening.draft.attachments) =>
      startSession(store, { node, instance, cwd }, { model, placement: "route", text, attachments, sends: false })
    try {
      if (source === undefined) {
        await startHere(expandedText(opening.draft).text)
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
  return (
    <ScrollView testID="new-session-form" className="flex-1" contentContainerClassName="gap-5 p-4" keyboardShouldPersistTaps="handled">
      {source === undefined ? <Carried draft={opening.draft} /> : <HandedOver handoff={handoff} />}
      {remotes.length > 0 && !pinned && (
        <Section title={MACHINE}>
          <Choice id="machine-self" label={THIS_MACHINE} selected={node === SELF_NODE} onPress={() => chooseNode(SELF_NODE)} />
          {remotes.map((remote) => {
            const why = newSessionRefusal(remote)
            return (
              <Choice
                key={remote.id}
                id={`machine-${remote.id}`}
                label={remote.label}
                detail={why ?? undefined}
                selected={node === remote.id}
                disabled={why !== null}
                onPress={() => chooseNode(remote.id)}
              />
            )
          })}
        </Section>
      )}
      {machine !== undefined && machine.instances.length > 1 && !pinned && (
        <Section title={INSTANCE}>
          {machine.instances.map((row) => (
            <Choice
              key={row.instance}
              id={`instance-${row.instance}`}
              label={`${PROCESS_KINDS[row.process_kind]} · PID ${row.pid}`}
              selected={instance === row.instance}
              disabled={newSessionRefusal(machine, row.instance) !== null}
              onPress={() => {
                setInstance(row.instance)
                setPlace(undefined)
                setWorktree(undefined)
              }}
            />
          ))}
        </Section>
      )}
      {!needsInstance && refusal === null && !pinned && (
        <Section title={PROJECT}>
          {projects === undefined && roots.length === 0 ? (
            <ActivityIndicator testID="projects-loading" />
          ) : places.length === 0 ? (
            <Text className="text-sm text-muted-foreground">{NO_PROJECTS}</Text>
          ) : (
            places.map((candidate) => (
              <Choice
                key={candidate.key}
                id={`place-${candidate.key}`}
                label={candidate.label}
                detail={candidate.project === undefined ? undefined : candidate.cwd}
                selected={candidate.key === place?.key}
                onPress={() => {
                  setPlace(candidate.key)
                  setWorktree(undefined)
                }}
              />
            ))
          )}
        </Section>
      )}
      {worktrees.length > 1 && place?.project !== undefined && (
        <Section title={WORKTREE}>
          {worktreeOutline(place.project).map(({ worktree: tree, depth }) => (
            <View key={tree.id} className={INDENTS[Math.min(depth, INDENTS.length - 1)]}>
              <Choice
                id={`worktree-${tree.id}`}
                label={tree.branch ?? DETACHED}
                detail={tree.main ? MAIN_CHECKOUT : tree.root}
                selected={tree.id === worktree?.id}
                onPress={() => setWorktree(tree.id)}
              >
                <Maker worktree={tree} />
              </Choice>
            </View>
          ))}
        </Section>
      )}
      {worktree !== undefined && source === undefined && (
        <Pressable
          testID="open-queue"
          accessibilityRole="button"
          onPress={() => router.push(queueHref({ node, instance: worktree.instance ?? instance, worktree: worktree.id }))}
          className="flex-row items-center gap-2 self-start rounded-md border border-border px-3 py-2"
        >
          <Icon icon={icons.board} size="sm" />
          <Text className="text-foreground">{PROJECT_QUEUE}</Text>
        </Pressable>
      )}
      {catalog !== null && (
        <Section title={MODEL}>
          <Choice id="model-default" label={DEFAULT_MODEL} detail={defaultName} selected={model === undefined} onPress={() => setModel(undefined)} />
          {modelGroups(catalog, "")
            .flatMap((group) => group.models)
            .map((candidate) => (
              <Choice
                key={candidate.id}
                id={`model-${candidate.id}`}
                label={candidate.name}
                detail={candidate.provider}
                selected={model === candidate.id}
                onPress={() => setModel(candidate.id)}
              />
            ))}
        </Section>
      )}
      {refusal !== null && (
        <Text testID="new-session-refusal" className="text-sm text-destructive">
          {refusal}
        </Text>
      )}
      {checkoutGone && (
        <Text testID="checkout-gone" className="text-sm text-destructive">
          {CHECKOUT_GONE}
        </Text>
      )}
      {error !== null && (
        <Text testID="new-session-error" className="text-sm text-destructive">
          {error}
        </Text>
      )}
      {note !== null && (
        <Text testID="handoff-note" className="text-sm text-muted-foreground">
          {note}
        </Text>
      )}
      <Pressable
        testID="start-session"
        accessibilityRole="button"
        disabled={!ready}
        onPress={() => void start()}
        className={`items-center rounded-md bg-primary px-4 py-3 ${ready ? "" : "opacity-50"}`}
      >
        {busy ? <ActivityIndicator /> : <Text className="font-medium text-primary-foreground">{START}</Text>}
      </Pressable>
    </ScrollView>
  )
}
