import { useCallback, useState } from "react"
import { Pressable, ScrollView, Text } from "react-native"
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
import { CheckoutReceipt } from "./checkout"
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
  return <ScrollView className="flex-1 bg-background" contentContainerClassName="gap-2 p-4 pb-12" testID="receipt-screen">
    <Text accessibilityRole="header" className="text-lg font-medium text-foreground">{turn?.state === "failed" || turn?.state === "cancelled" ? NOTES.partial : NOTES.final}</Text>
    {turn && <Text selectable className="text-xs text-muted-foreground">Turn {turn.messageId ?? turn.id} · {turn.state}</Text>}
    <Text selectable className="text-foreground">{replyText(session, turn)}</Text>
    <Text accessibilityRole="header" className="text-lg font-medium text-foreground">{NOTES.files}</Text>
    {connected && turn?.messageId ? <TurnFiles key={key} session={sessionId} message={turn.messageId} draft={draft} /> : <Text className="text-muted-foreground">{NOTES.unknown}</Text>}
    {tree && !tree.folder ? <CheckoutReceipt key={`${tree.id}:${key}`} connection={connection} node={node} session={sessionId} tree={tree} draft={draft} /> : <Text className="text-muted-foreground">{discovery?.error ?? (discovery?.value ? NOTES.noCheckout : NOTES.loadingProjects)}</Text>}
    <Pressable accessibilityRole="button" className="min-h-11 justify-center" onPress={() => setRefresh(value => value + 1)}><Text className="text-foreground">{NOTES.refresh}</Text></Pressable>
  </ScrollView>
}
