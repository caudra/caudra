import { useContext, useEffect, useState, type ReactNode } from "react"
import { ActivityIndicator, Pressable, ScrollView, Text, View } from "react-native"
import { useShallow } from "zustand/react/shallow"

import { modelGroups } from "@/composer/catalog"
import { EMPTY_DRAFT, hasPrompt, type Draft } from "@/composer/draft"
import { expandedText } from "@/composer/pastes"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { linkedPlace } from "@/navigation/prompt-link"
import type { NodeInstance } from "@/nodes/api"
import { soleInstance } from "@/nodes/routing"
import { NO_PROJECTS, type Project } from "@/projects/api"
import { placeOptions } from "@/sessions/place"
import { START_FAILED, startModels, startSession } from "@/sessions/start"
import { newSessionRefusal, projectsOf, remoteMachines, StoreContext, useApp } from "@/store"
import { useLeaveScreen } from "~/navigation/leave-screen"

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
const PROCESS_KINDS: Record<NodeInstance["process_kind"], string> = { tui: "Terminal UI", headless: "Headless", server: "Server" }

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

function Choice({ id, label, detail, selected, disabled = false, onPress }: { id: string; label: string; detail?: string; selected: boolean; disabled?: boolean; onPress: () => void }) {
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
    </Pressable>
  )
}

/** What a new session starts with: a draft that waits in its composer, and the machine and project to offer first. */
export interface NewSessionStart {
  draft: Draft
  node?: NodeId
  project?: string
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

/** Picks a machine, a project, its worktree and a model, then starts a session there and leaves for its chat,
 * where `start`'s draft waits unsent. */
export function NewSession({ start: opening = BLANK_START }: { start?: NewSessionStart }) {
  const store = useContext(StoreContext)!
  const online = useApp((state) => state.connection === "online")
  const refreshNodes = useApp((state) => state.refreshNodes)
  const refreshProjects = useApp((state) => state.refreshProjects)
  const refreshModels = useApp((state) => state.refreshModels)
  const remotes = useApp(useShallow(remoteMachines))
  const [chosenNode, setNode] = useState<NodeId>(opening.node ?? SELF_NODE)
  const node = chosenNode === SELF_NODE || remotes.some((remote) => remote.id === chosenNode) ? chosenNode : SELF_NODE
  const machine = remotes.find((remote) => remote.id === node)
  const [chosenInstance, setInstance] = useState<string>()
  const instance = chosenInstance ?? soleInstance(machine)?.instance
  const refusal = machine === undefined ? null : newSessionRefusal(machine, instance)
  const { needsInstance, projects, roots } = placeOptions(machine, instance, useApp((state) => projectsOf(state, node)))
  const places: Place[] = [
    ...(projects ?? []).map((project) => ({ key: project.id, label: project.name, cwd: project.root, project })),
    ...roots.map((root) => ({ key: `${ROOT}${root}`, label: root, cwd: root })),
  ]
  const [chosenPlace, setPlace] = useState<string>()
  const linked = linkedPlace(projects ?? [], opening.project)
  const place = places.find((candidate) => candidate.key === chosenPlace) ?? places.find((candidate) => candidate.key === linked?.id) ?? places[0]
  const worktrees = place?.project?.worktrees ?? []
  const [chosenWorktree, setWorktree] = useState<string>()
  const worktree = worktrees.find((tree) => tree.id === chosenWorktree) ?? worktrees.find((tree) => tree.main)
  const cwd = worktree?.root ?? place?.cwd
  const catalog = useApp((state) => startModels(state, node, instance))
  const [model, setModel] = useState<string>()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const leave = useLeaveScreen()
  const reachable = online && refusal === null && !needsInstance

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
    if (cwd === undefined) return
    setBusy(true)
    setError(null)
    try {
      await startSession(store, { node, instance, cwd }, { model, placement: "route", text: expandedText(opening.draft).text, attachments: opening.draft.attachments, sends: false })
      leave()
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : START_FAILED)
    } finally {
      setBusy(false)
    }
  }

  const ready = reachable && cwd !== undefined && !busy
  const defaultName = catalog?.models.find((candidate) => candidate.id === catalog.defaultModel)?.name
  return (
    <ScrollView testID="new-session-form" className="flex-1" contentContainerClassName="gap-5 p-4" keyboardShouldPersistTaps="handled">
      <Carried draft={opening.draft} />
      {remotes.length > 0 && (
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
      {machine !== undefined && machine.instances.length > 1 && (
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
      {!needsInstance && refusal === null && (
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
      {worktrees.length > 1 && (
        <Section title={WORKTREE}>
          {worktrees.map((tree) => (
            <Choice
              key={tree.id}
              id={`worktree-${tree.id}`}
              label={tree.branch ?? DETACHED}
              detail={tree.main ? MAIN_CHECKOUT : tree.root}
              selected={tree.id === worktree?.id}
              onPress={() => setWorktree(tree.id)}
            />
          ))}
        </Section>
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
      {error !== null && (
        <Text testID="new-session-error" className="text-sm text-destructive">
          {error}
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
