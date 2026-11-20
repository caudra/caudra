import { useCallback, useState } from "react"
import { Pressable, Text, View } from "react-native"
import { router, useFocusEffect } from "expo-router"
import { draftRefusal, EMPTY_DRAFT } from "@/composer/draft"
import type { NodeId } from "@/lib/node"
import { finishedTurn, replyText } from "@/receipt/turn"
import { NOTES } from "@/receipt/review"
import { useRead } from "./read"
import { chatOpenFor, projectsOf, useApp } from "@/store"
import { selectedWorktree } from "@/workbench/model"
import { chatHref } from "~/navigation/routes"
import type { ServerConnection } from "~/servers/connection"
import { nativeNotifier } from "~/servers/notifier"
import { SectionScroll } from "~/ui/section-scroll"
import { useCheckoutSections } from "./checkout"
import { TurnFiles } from "./files"

export function ReceiptScreen({ connection, node, sessionId }: { connection: Pick<ServerConnection, "request" | "store" | "show" | "leave">; node: NodeId; sessionId: string }) {
  const session = useApp(state => state.sessions[sessionId])
  const connected = useApp(state => chatOpenFor(state, sessionId))
  const tree = useApp(state => {
    const owner = session ?? state.known[sessionId]
    return selectedWorktree(projectsOf(state, node)?.filter(tree => tree.instance === owner?.instance) ?? null, sessionId, owner?.cwd ?? null)
  })
  const [refresh, setRefresh] = useState(0)
  const discovery = useRead(useCallback(async () => {
    const store = connection.store
    const before = projectsOf(store.getState(), node)
    await store.getState().refreshProjects()
    const state = store.getState()
    if (before === projectsOf(state, node)) throw new Error(state.projectsError ? `${NOTES.unknownCheckout} · ${state.projectsError}` : NOTES.unknownCheckout)
    return true
  }, [connection, node, refresh]))
  useFocusEffect(useCallback(() => {
    connection.show(sessionId, node)
    return () => connection.leave(sessionId)
  }, [connection, sessionId, node]))

  function draft(text: string) {
    const state = connection.store.getState()
    const previous = state.drafts[sessionId] ?? EMPTY_DRAFT
    const next = { ...previous, text: previous.text ? `${previous.text}\n\n${text}` : text }
    const refusal = draftRefusal(next)
    if (refusal) return nativeNotifier.error(refusal)
    state.setDraft(sessionId, next)
    router.dismissTo(chatHref(node, sessionId))
  }

  const turn = session && finishedTurn(session)
  const key = `${turn?.messageId ?? turn?.id}:${refresh}`
  const checkout = useCheckoutSections({ connection, tree: tree && !tree.folder ? tree : null, node, session: sessionId, revision: key, draft })
  return <View testID="receipt-screen" className="flex-1 bg-background">
    <View className="flex-row items-center justify-end gap-2 border-b border-border px-4">
      {turn && <Text selectable className="flex-1 text-xs text-muted-foreground">Turn {turn.messageId ?? turn.id} · {turn.state}</Text>}
      <Pressable accessibilityRole="button" className="min-h-11 justify-center" onPress={() => setRefresh(value => value + 1)}><Text className="text-foreground">{NOTES.refresh}</Text></Pressable>
    </View>
    <SectionScroll sections={[
      { key: "reply", title: turn?.state === "failed" || turn?.state === "cancelled" ? NOTES.partial : NOTES.final, body: <Text selectable className="text-foreground">{replyText(session, turn)}</Text> },
      { key: "files", title: NOTES.files, body: connected && turn?.messageId ? <TurnFiles key={key} session={sessionId} message={turn.messageId} draft={draft} /> : <Text className="text-muted-foreground">{NOTES.unknown}</Text> },
      ...checkout,
    ]} after={!checkout.length && <Text className="text-muted-foreground">{discovery?.error ?? (discovery?.value ? NOTES.noCheckout : NOTES.loadingProjects)}</Text>} />
  </View>
}
