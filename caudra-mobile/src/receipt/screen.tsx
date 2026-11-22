import { useCallback, useState } from "react"
import { RefreshControl, Text, View } from "react-native"
import { router, Stack, useFocusEffect } from "expo-router"
import type { NodeId } from "@/lib/node"
import { finishedTurn, replyText } from "@/receipt/turn"
import { NOTES, RECEIPT_LABEL } from "@/receipt/review"
import { useRead } from "./read"
import { chatOpenFor, projectsOf, useApp } from "@/store"
import { selectedWorktree } from "@/workbench/model"
import { chatHref } from "~/navigation/routes"
import type { ServerConnection } from "~/servers/connection"
import { nativeNotifier } from "~/servers/notifier"
import { icons } from "~/ui/icons"
import { Notice } from "~/ui/notice"
import { SectionScroll } from "~/ui/section-scroll"
import { HeaderAction } from "~/workbench/header-action"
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
    const refusal = connection.store.getState().updateOutsideDraft(sessionId, (previous) => ({ ...previous, text: previous.text ? `${previous.text}\n\n${text}` : text }), { requireSendable: true })
    if (refusal) return nativeNotifier.error(refusal)
    router.dismissTo(chatHref(node, sessionId))
  }

  const turn = session && finishedTurn(session)
  const key = `${turn?.messageId ?? turn?.id}:${refresh}`
  const checkout = useCheckoutSections({ connection, tree: tree && !tree.folder ? tree : null, node, session: sessionId, revision: key, draft })
  const reload = () => setRefresh(value => value + 1)
  return <View testID="receipt-screen" className="flex-1 bg-background">
    <Stack.Screen options={{
      title: RECEIPT_LABEL,
      headerRight: ({ tintColor }) => <HeaderAction testID="receipt-refresh" label={NOTES.refresh} icon={icons.refresh} tint={tintColor} onPress={reload} />,
    }} />
    <SectionScroll
      refreshControl={<RefreshControl refreshing={refresh > 0 && !discovery} onRefresh={reload} />}
      sections={[
        { key: "reply", title: turn?.state === "failed" || turn?.state === "cancelled" ? NOTES.partial : NOTES.final, body: <Text selectable className="text-foreground">{replyText(session, turn)}</Text> },
        { key: "files", title: NOTES.files, body: connected && turn?.messageId ? <TurnFiles key={key} session={sessionId} message={turn.messageId} draft={draft} /> : <Notice text={NOTES.unknown} /> },
        ...checkout,
      ]}
      after={!checkout.length && <Notice tone={discovery?.error ? "danger" : "info"} text={discovery?.error ?? (discovery?.value ? NOTES.noCheckout : NOTES.loadingProjects)} />}
    >
      {turn && <Text selectable className="text-xs text-muted-foreground">Turn {turn.messageId ?? turn.id} · {turn.state}</Text>}
    </SectionScroll>
  </View>
}
