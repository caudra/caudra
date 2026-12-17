import { useEffect, useRef, useState } from "react"
import { ActivityIndicator, FlatList, Pressable, SectionList, Text, TextInput, View } from "react-native"
import { router } from "expo-router"
import { useShallow } from "zustand/react/shallow"

import { SELF_NODE, type NodeId } from "@/lib/node"
import type { SessionPage } from "@/sessions/api"
import type { TriageFilter } from "@/sessions/triage"
import { projectGroup, worktreeGroup, type Project, type SessionGroup } from "@/projects/api"
import { remoteMachines, useApp } from "@/store"
import { NEW_SESSION_ROUTE } from "~/navigation/routes"
import type { ServerConnection } from "~/servers/connection"
import { useServerName } from "~/servers/use-server-name"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"
import { IconButton } from "~/ui/icon-button"
import { SessionList } from "~/sessions/session-list"
import { SessionRow } from "~/sessions/session-row"

type Scope = { node: NodeId; projectId: string; checkout?: string }
type Machine = { id: NodeId; label: string; projects?: Project[] | null }
const VIEWS = ["Projects", "Sessions"] as const

function Projects({ machines, pick }: { machines: Machine[]; pick: (scope?: Scope) => void }) {
  const [query, setQuery] = useState("")
  const words = query.trim().toLowerCase()
  const matches = (text: string) => text.toLowerCase().includes(words)
  const sections = machines.map(machine => ({
    key: machine.id, machine,
    data: (machine.projects ?? []).filter(project => matches(`${machine.label} ${project.name} ${project.root}`) || project.worktrees?.some(tree => matches(`${tree.root} ${tree.branch ?? ""}`))),
  })).filter(section => !words || section.data.length)
  return <>
    <View className="mx-4 mb-2 flex-row items-center gap-2 rounded-xl bg-muted px-3">
      <Icon icon={icons.search} className="text-muted-foreground" />
      <TextInput className="min-h-12 flex-1 text-base text-foreground" accessibilityLabel="Search projects and branches" placeholder="Search projects and branches" value={query} onChangeText={setQuery} autoCapitalize="none" autoCorrect={false} />
    </View>
    <SectionList sections={sections} stickySectionHeadersEnabled keyboardShouldPersistTaps="handled" keyExtractor={project => project.id}
      ListHeaderComponent={<Pressable accessibilityRole="button" className="min-h-12 flex-row items-center gap-3 px-4 active:bg-muted" onPress={() => pick()}><Icon icon={icons.grouping} /><Text className="text-base font-medium text-foreground">All projects</Text></Pressable>}
      ListEmptyComponent={<Text className="p-4 text-muted-foreground">No matching projects</Text>}
      renderSectionHeader={({ section: { machine, data } }) => <View className="bg-background px-4 py-2">
        <View className="flex-row items-center gap-2"><Icon icon={icons.server} size="sm" className="text-muted-foreground" /><Text className="font-medium text-muted-foreground">{machine.label}</Text></View>
        {!data.length && <Text className="py-3 text-muted-foreground">{machine.projects ? "No projects" : "Projects unavailable"}</Text>}
      </View>}
      renderItem={({ item: project, section: { machine } }) => {
        const scope = { node: machine.id, projectId: project.id }
        return <View className="border-b border-border pb-1">
          <Pressable accessibilityRole="button" onPress={() => pick(scope)} className="min-h-12 flex-row items-center gap-3 px-4 active:bg-muted">
            <Icon icon={icons.folder} /><Text className="flex-1 text-base font-semibold text-foreground" numberOfLines={1}>{project.name}</Text><Icon icon={icons.forward} size="sm" />
          </Pressable>
          {project.worktrees?.map(tree => <Pressable key={tree.id} accessibilityRole="button" onPress={() => pick({ ...scope, checkout: tree.id })} className="min-h-12 flex-row items-center gap-3 pl-11 pr-4 active:bg-muted">
            <Icon icon={icons.changes} size="sm" className="text-muted-foreground" />
            <View className="flex-1"><Text className="text-foreground" numberOfLines={1}>{tree.branch ?? tree.root}</Text>
              {tree.branch && <Text className="text-xs text-muted-foreground" numberOfLines={1} ellipsizeMode="head">{tree.root}</Text>}
            </View>
            <Text className="text-xs tabular-nums text-muted-foreground">{tree.sessions.length}</Text>
          </Pressable>)}
        </View>
      }} />
  </>
}

type WorkspaceConnection = Pick<ServerConnection, "reconnect" | "groupedSessions">

function ScopedSessions({ group, connection }: { group: SessionGroup; connection: WorkspaceConnection }) {
  const online = useApp(state => state.connection === "online")
  const listed = useApp(state => state.listed)
  const [page, setPage] = useState<SessionPage>()
  const [error, setError] = useState(false)
  const [loading, setLoading] = useState(false)
  const generation = useRef(0)
  async function load(cursor?: string) {
    if (!online) return
    const request = ++generation.current
    setError(false)
    setLoading(true)
    try {
      const next = await connection.groupedSessions(group, cursor)
      if (generation.current !== request) return
      setPage(previous => {
        if (!cursor || !previous) return next
        const sessions = new Map(previous.sessions.map(row => [row.id, row]))
        for (const row of next.sessions) sessions.set(row.id, row)
        return { ...next, sessions: [...sessions.values()] }
      })
    } catch {
      if (generation.current === request) setError(true)
    } finally {
      if (generation.current === request) setLoading(false)
    }
  }
  useEffect(() => {
    void load()
    return () => { generation.current++ }
  }, [online, listed, group.sessions])
  return <FlatList testID="sessions" data={page?.sessions ?? []} keyExtractor={row => row.id}
    renderItem={({ item }) => <SessionRow session={item} />}
    refreshing={loading && !page?.nextCursor} onRefresh={() => void load()}
    onEndReached={() => { if (!loading && !error && page?.nextCursor) void load(page.nextCursor) }}
    ListEmptyComponent={!online || (!loading && !error && page) ? <Text className="p-4 text-muted-foreground">{online ? "No sessions here" : "Connect to load sessions"}</Text> : undefined}
    ListFooterComponent={error ? <Pressable accessibilityRole="button" className="p-4" onPress={() => void load(page?.nextCursor ?? undefined)}><Text className="text-destructive">Could not load sessions · Retry</Text></Pressable> : loading && page?.nextCursor ? <ActivityIndicator /> : undefined} />
}

export function Workspace({ connection, initialFilter, initialProjects = false }: { connection: WorkspaceConnection; initialFilter?: TriageFilter; initialProjects?: boolean }) {
  const [projects, showProjects] = useState(initialProjects)
  const [scope, setScope] = useState<Scope>()
  const serverName = useServerName()
  const local = useApp(state => state.projectTree)
  const error = useApp(state => state.projectsError)
  const remote = useApp(state => state.nodeProjects)
  const nodes = useApp(useShallow(remoteMachines))
  const online = useApp(state => state.connection === "online")
  const refreshNodes = useApp(state => state.refreshNodes)
  const refreshProjects = useApp(state => state.refreshProjects)
  useEffect(() => {
    if (online && (projects || scope)) void refreshNodes().then(() => refreshProjects())
  }, [online, projects, scope, refreshNodes, refreshProjects])
  const machines: Machine[] = [{ id: SELF_NODE, label: serverName, projects: local }, ...nodes.map(node => ({ ...node, projects: remote[node.id] }))]
  const machine = machines.find(item => item.id === scope?.node)
  const project = machine?.projects?.find(item => item.id === scope?.projectId)
  const checkout = project?.worktrees?.find(tree => tree.id === scope?.checkout)
  const pick = (next?: Scope) => { setScope(next); showProjects(false) }
  const group = !scope || !project ? null : checkout ? worktreeGroup({ ...checkout, node: scope.node })
    : scope.checkout ? null : projectGroup({ ...project, node: scope.node })
  return <View className="flex-1">
    <View accessibilityRole="tablist" className="mx-4 my-3 flex-row rounded-2xl bg-muted p-1">
      {VIEWS.map(label => {
        const selected = (label === "Projects") === projects
        return <Pressable key={label} accessibilityRole="tab" accessibilityState={{ selected }} onPress={() => showProjects(label === "Projects")}
          className={`min-h-12 flex-1 items-center justify-center rounded-xl ${selected ? "bg-background" : ""}`}>
          <Text className={selected ? "font-semibold text-foreground" : "text-muted-foreground"}>{label}</Text>
        </Pressable>
      })}
    </View>
    {projects && error && <Pressable onPress={() => void refreshProjects()} accessibilityRole="button" className="p-4"><Text className="text-destructive">{error} · Retry</Text></Pressable>}
    {projects ? online && !local && !error ? <ActivityIndicator /> : <Projects machines={machines} pick={pick} /> : !scope ? <SessionList connection={connection} initialFilter={initialFilter} /> : <>
      <View className="mx-4 flex-row items-center gap-2 border-b border-border pb-2">
        <Pressable accessibilityRole="button" className="min-h-12 flex-1 justify-center" onPress={() => showProjects(true)}>
          <Text className="text-xs text-muted-foreground">{machine?.label}</Text>
          <Text className="text-base font-semibold text-foreground">{project && (!scope.checkout || checkout) ? [project.name, checkout?.branch ?? checkout?.root].filter(Boolean).join(" / ") : "Project unavailable"}</Text>
        </Pressable>
        {project && (!scope.checkout || checkout) && online && <IconButton icon={icons.newSession} label="New session here" onPress={() => router.push({ pathname: NEW_SESSION_ROUTE, params: scope })} />}
        <IconButton icon={icons.deny} label="All projects" onPress={() => pick()} />
      </View>
      {group && <ScopedSessions key={group.sessions} group={group} connection={connection} />}
    </>}
  </View>
}
