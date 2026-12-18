import { useCallback, useMemo, useRef, useState } from "react"
import { ActivityIndicator, Modal, Text, View, type ColorValue, type TextInputInstance } from "react-native"
import { Stack, useFocusEffect, useLocalSearchParams } from "expo-router"
import { useHeaderHeight } from "expo-router/react-navigation"
import { KeyboardAvoidingView } from "react-native-keyboard-controller"
import { useSafeAreaInsets } from "react-native-safe-area-context"

import { useTurnEndRefresh } from "@/changes/turn-end-refresh"
import { FIND } from "@/chat/navigation"
import { useEarlierHistory } from "@/chat/transcript"
import { lastPrompt } from "@/chat/turns"
import type { ChatSession } from "@/chat/types"
import { SESSION_CONTROLS } from "@/controls/model"
import { nodeIdSchema, type NodeId } from "@/lib/node"
import { linkedPrompt, linkedServer } from "@/navigation/prompt-link"
import { sessionLabel } from "@/sessions/api"
import { projectsOf, sessionWritable, StoreContext, useApp, type AppState } from "@/store"
import { selectedWorktree } from "@/workbench/model"
import type { Worktree } from "@/projects/api"
import { GitGraph, type GitGraphHandle } from "~/git-graph/git-graph"
import { AttentionSeat } from "~/asks/attention"
import { ActivityLine } from "~/chat/activity"
import { BtwSheet } from "~/chat/btw-sheet"
import { ChatSheets } from "~/chat/chat-sheets"
import { LoadFailure } from "~/chat/load-failure"
import { MediaScopeContext, type MediaScope } from "~/chat/media"
import { MessageList } from "~/chat/message-list"
import { PlanReady } from "~/chat/plan-ready"
import { useSavedTranscript } from "~/chat/saved-transcript"
import { RowServices } from "~/chat/services"
import { OpenSheet, RowScopeContext, ShowCallInChat, type ChatSheet, type RowScope } from "~/chat/sheets"
import { useChatReveal, useShowCall } from "~/chat/show-in-chat"
import { Composer } from "~/composer/composer"
import { PlanChoiceSheet } from "~/composer/plan-choice"
import { FollowAction } from "~/push/follow-action"
import { LinkedServer } from "~/intents/linked-server"
import { useLinkedPrompt } from "~/intents/use-linked-prompt"
import { useLastScreen } from "~/navigation/remember-screen"
import type { ServerConnection } from "~/servers/connection"
import { ConnectionNote } from "~/servers/connection-note"
import { routeSubtitle, useRouteSheet, type RoutedConnection } from "~/servers/route-label"
import { SavedCopyNote } from "~/servers/saved-copy-note"
import { ServerScreen } from "~/servers/server-screen"
import { NextBlocked } from "~/sessions/next-blocked"
import { FullScreenExit, fullScreenPadding, useFullScreen } from "~/ui/full-screen"
import { HeaderTitleButton } from "~/ui/header-title-button"
import { EdgeNavigation } from "~/navigation/edge-navigation"
import type { SwitcherTab } from "~/navigation/switcher"
import { icons } from "~/ui/icons"
import { KeepAwakeButton, useKeepScreenOn } from "~/ui/keep-awake"
import { HeaderAction } from "~/workbench/header-action"

const LOADING = "Loading…"
const READY = "ready"
const FILL = { flex: 1 }
const SCREEN_KIND = "chat"
const GIT_GRAPH = "Git Graph"

function Conversation({
  session,
  tree,
  sheet,
  setSheet,
  onFullScreen,
  closeFind,
}: {
  session: ChatSession
  tree: Worktree | null
  sheet: ChatSheet | null
  setSheet: (sheet: ChatSheet | null) => void
  onFullScreen: () => void
  closeFind?: () => void
}) {
  const writable = useApp((state) => sessionWritable(state, session.id))
  const ready = writable && session.readiness === READY
  const running = session.turn !== null
  const earlier = useEarlierHistory(session)
  const insets = useSafeAreaInsets()
  const messageBox = useRef<TextInputInstance>(null)
  useTurnEndRefresh(session.id, lastPrompt(session.turns), running)
  const media = useMemo<MediaScope>(() => ({ session: session.id, node: session.node, cwd: session.cwd, tree }), [tree, session.id, session.node, session.cwd])
  const scope = useMemo<RowScope>(() => ({ sessionId: session.id, callSessionId: session.id, nested: false }), [session.id])
  const reveal = useChatReveal(session.id, null)
  const showCall = useShowCall(session.id, setSheet)
  return (
    <MediaScopeContext value={media}>
      <OpenSheet value={setSheet}>
        <RowScopeContext value={scope}>
          <View className="flex-1 bg-background" style={{ paddingBottom: insets.bottom }}>
            <AttentionSeat sessionId={session.id} asks={session.asks} writable={writable}>
              <RowServices rootSessionId={session.id} sessionId={session.id}>
                <MessageList key={session.id} sessionId={session.id} running={running} closeFind={closeFind} footers reveal={reveal.site} onRevealed={reveal.revealed}
                  onStartReached={earlier?.failed ? undefined : earlier?.read} loadingEarlier={earlier?.reading} retryEarlier={earlier?.failed ? earlier.read : undefined} />
              </RowServices>
              <ActivityLine session={session} />
            </AttentionSeat>
            <PlanReady sessionId={session.id} ready={ready} onRefine={() => messageBox.current?.focus()} />
            <View className={closeFind ? "hidden" : undefined}>
              <Composer ref={messageBox} session={session} ready={ready} />
            </View>
            <BtwSheet sessionId={session.id} ready={ready} />
            <PlanChoiceSheet sessionId={session.id} />
          </View>
          <ShowCallInChat value={showCall}>
            <ChatSheets sessionId={session.id} sheet={sheet} open={setSheet} close={() => setSheet(null)} onFullScreen={onFullScreen} />
          </ShowCallInChat>
        </RowScopeContext>
      </OpenSheet>
    </MediaScopeContext>
  )
}

/** The session's title, with the route the phone reaches its server by under it. */
function ChatTitle({ connection, title, tint, open }: { connection: RoutedConnection; title: string; tint: ColorValue | undefined; open: () => void }) {
  const route = useRouteSheet(connection)
  return <>
    <HeaderTitleButton title={title} tint={tint} subtitle={routeSubtitle(route)} label="Switch session" testID="switch-session" onPress={open} />
    {route.sheet}
  </>
}

function loadFailure(state: AppState, sessionId: string): string | null {
  return state.sessions[sessionId]?.failure ?? (state.activeSessionId === sessionId ? state.chatError : null)
}

function SessionChat({ connection, node, sessionId, prompt }: { connection: ServerConnection; node: NodeId; sessionId: string; prompt: string }) {
  useLinkedPrompt(sessionId, prompt)
  useLastScreen({ server: connection.id, kind: "chat", node, session: sessionId })
  const listed = useApp((state) => state.known[sessionId])
  const session = useApp((state) => state.sessions[sessionId])
  const failure = useApp((state) => loadFailure(state, sessionId))
  const savedAt = useSavedTranscript(sessionId)
  const title = listed ? sessionLabel(listed, session?.title) : (session?.title ?? sessionId)
  const insets = useSafeAreaInsets()
  const headerHeight = useHeaderHeight()
  const [sheet, setSheet] = useState<ChatSheet | null>(null)
  const [switching, setSwitching] = useState<SwitcherTab | null>(null)
  const [finding, setFinding] = useState(false)
  const projects = useApp(state => projectsOf(state, node))
  const tree = useMemo(() => selectedWorktree(projects, sessionId, session?.cwd ?? null), [projects, sessionId, session?.cwd])
  const [graph, setGraph] = useState<Worktree | null>(null)
  const graphRef = useRef<GitGraphHandle>(null)
  const closeGraph = useCallback(() => setGraph(null), [])
  const closeFind = useCallback(() => setFinding(false), [])
  const fullScreen = useFullScreen(SCREEN_KIND)
  const keepAwake = useKeepScreenOn(SCREEN_KIND)

  useFocusEffect(
    useCallback(() => {
      connection.show(sessionId, node)
      const state = connection.store.getState()
      if (state.connection === "online" && !projectsOf(state, node)) void state.refreshProjects()
      return () => {
        setGraph(null)
        connection.leave(sessionId)
      }
    }, [connection, node, sessionId])
  )

  return (
    <EdgeNavigation connection={connection} sessionId={sessionId} tab={switching} show={setSwitching}>
    <KeyboardAvoidingView
      testID="chat"
      behavior="padding"
      keyboardVerticalOffset={headerHeight - insets.bottom}
      style={[FILL, fullScreenPadding(fullScreen.full, insets)]}
    >
      {/* The header renders outside this screen's providers, and outlives them while a sign-out leaves the chat. */}
      <Stack.Screen options={{ title, headerShown: !fullScreen.full, headerTitle: ({ tintColor }) => <ChatTitle connection={connection} title={title} tint={tintColor} open={() => setSwitching("Sessions")} />, headerRight: ({ tintColor }) => (
        <StoreContext.Provider value={connection.store}>
          <View className="flex-row">
            {tree && !tree.folder && <HeaderAction testID="chat-graph" label={GIT_GRAPH} icon={icons.changes} tint={tintColor} onPress={() => setGraph(tree)} />}
            <HeaderAction testID="chat-find" label={FIND} icon={icons.search} tint={tintColor} disabled={!session} onPress={() => setFinding(!finding)} />
            <FollowAction server={connection.id} node={node} session={sessionId} tint={tintColor} />
            <HeaderAction testID="chat-controls" label={SESSION_CONTROLS} icon={icons.controls} tint={tintColor} onPress={() => setSheet({ kind: "controls" })} />
          </View>
        </StoreContext.Provider>
      ) }} />
      <ConnectionNote connection={connection} />
      <NextBlocked sessionId={sessionId} />
      {savedAt !== null && <SavedCopyNote savedAt={savedAt} />}
      {failure !== null && <LoadFailure failure={failure} sessionId={sessionId} node={node} />}
      {session !== undefined ? (
        <Conversation session={session} tree={tree} sheet={sheet} setSheet={setSheet} onFullScreen={fullScreen.enter} closeFind={finding ? closeFind : undefined} />
      ) : (
        failure === null && (
          <View testID="chat-loading" className="flex-row items-center gap-2 p-4">
            <ActivityIndicator />
            <Text className="text-sm text-muted-foreground">{LOADING}</Text>
          </View>
        )
      )}
      {fullScreen.full && <FullScreenExit onExit={fullScreen.exit} onBack={fullScreen.leave} actions={<KeepAwakeButton action={keepAwake} />} />}
      {graph && <Modal visible onRequestClose={() => { if (!graphRef.current?.back()) closeGraph() }} statusBarTranslucent navigationBarTranslucent>
        <View className="flex-1 bg-background" style={{ paddingTop: insets.top, paddingBottom: insets.bottom }}>
          <GitGraph ref={graphRef} connection={connection} tree={graph} node={node} onClose={closeGraph} />
        </View>
      </Modal>}
    </KeyboardAvoidingView>
    </EdgeNavigation>
  )
}

export default function Chat() {
  const params = useLocalSearchParams<{ node: string; session: string; prompt?: string; server?: string }>()
  return (
    <LinkedServer server={linkedServer(params)}>
      <ServerScreen>
        {(connection) => <SessionChat connection={connection} node={nodeIdSchema.parse(params.node)} sessionId={params.session} prompt={linkedPrompt(params)} />}
      </ServerScreen>
    </LinkedServer>
  )
}
