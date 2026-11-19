import { useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react"
import { ActivityIndicator, Pressable, ScrollView, Text, View } from "react-native"
import { router, useFocusEffect } from "expo-router"

import { boardApi } from "@/board/api"
import type { WorktreeRef } from "@/center/model"
import { assignedIssues, issueSource, queueCards, type HandoffSource } from "@/dispatch/handoff"
import { StoreContext, useApp } from "@/store"
import { handoffHref } from "~/navigation/routes"
import { useRead } from "~/receipt/read"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

export const HAND_TO_CAUDRA = "Hand to Caudra"
export const NO_CARDS = "No open cards on this project's board."
export const NO_ISSUES = "No open issues."
export const INVALID_QUEUE_LINK = "This link does not name a checkout."
const CARDS = "Board"
const ISSUES = "Issues"
const REFRESH = "Refresh"

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <View className="gap-2">
      <Text accessibilityRole="header" className="text-sm font-medium text-muted-foreground">
        {title}
      </Text>
      {children}
    </View>
  )
}

function Note({ text, failed = false }: { text: string; failed?: boolean }) {
  return <Text className={`text-sm ${failed ? "text-destructive" : "text-muted-foreground"}`}>{text}</Text>
}

function QueueRow({ id, title, detail, onHand }: { id: string; title: string; detail: string; onHand: () => void }) {
  return (
    <View className="flex-row items-center gap-3 rounded-md border border-border px-3 py-2">
      <View className="flex-1">
        <Text numberOfLines={2} className="text-foreground">
          {title}
        </Text>
        <Text numberOfLines={1} className="text-xs text-muted-foreground">
          {detail}
        </Text>
      </View>
      <Pressable
        testID={`hand-${id}`}
        accessibilityRole="button"
        accessibilityLabel={`${HAND_TO_CAUDRA}: ${title}`}
        onPress={onHand}
        className="flex-row items-center gap-1 rounded-md bg-primary px-3 py-2"
      >
        <Icon icon={icons.newSession} size="sm" className="text-primary-foreground" />
        <Text className="text-sm font-medium text-primary-foreground">{HAND_TO_CAUDRA}</Text>
      </Pressable>
    </View>
  )
}

/** The open cards of the board of the project `place` checks out, and the open issues of its repository, each to hand to a new session. */
export function ProjectQueue({ place }: { place: WorktreeRef }) {
  const store = useContext(StoreContext)!
  const online = useApp((state) => state.connection === "online")
  const catalog = useApp((state) => state.integrations)
  const refreshIntegrations = useApp((state) => state.refreshIntegrations)
  const forge = useApp((state) => state.integrationsClient)
  const catalogError = useApp((state) => state.integrationsError)
  const [attempt, setAttempt] = useState(0)
  const { node, instance, worktree } = place
  const client = useMemo(() => store.getState().worktreeClient({ node, instance, worktree }), [store, node, instance, worktree])

  useEffect(() => {
    if (online) void refreshIntegrations()
  }, [online, refreshIntegrations, attempt])

  const cards = useRead(
    useCallback(async () => {
      if (!online) return null
      const board = await boardApi(client).board()
      return { lanes: board.lanes, cards: queueCards(board) }
    }, [client, online, attempt]),
  )
  const status = useRead(useCallback(async () => (online ? await client.status() : null), [client, online, attempt]))
  const found = catalog === null ? null : issueSource(catalog, status?.value?.remote)
  const connection = found?.connection
  const repo = found?.repo
  const issues = useRead(
    useCallback(
      async () => (online && connection !== undefined && repo !== undefined ? { connection, repo, items: await assignedIssues(forge.issues, { connection, repo }) } : null),
      [forge, connection, repo, online, attempt],
    ),
  )
  const issuesError = status?.error ?? issues?.error ?? (catalogError === null ? undefined : catalogError.message)
  const lane = (id: string) => cards?.value?.lanes.find((candidate) => candidate.id === id)?.name ?? ""
  const handing = useRef(false)
  useFocusEffect(
    useCallback(() => {
      handing.current = false
    }, []),
  )
  function hand(source: HandoffSource) {
    if (handing.current) return
    handing.current = true
    router.push(handoffHref(source))
  }

  return (
    <ScrollView testID="project-queue" className="flex-1" contentContainerClassName="gap-5 p-4">
      <Section title={CARDS}>
        {cards?.error !== undefined ? (
          <Note text={cards.error} failed />
        ) : cards?.value == null ? (
          <ActivityIndicator testID="queue-loading" />
        ) : cards.value.cards.length === 0 ? (
          <Note text={NO_CARDS} />
        ) : (
          cards.value.cards.map((card) => (
            <QueueRow key={card.id} id={card.id} title={card.title} detail={lane(card.lane)} onHand={() => hand({ kind: "card", place, card: card.id })} />
          ))
        )}
      </Section>
      {issuesError !== undefined && (
        <Section title={ISSUES}>
          <Note text={issuesError} failed />
        </Section>
      )}
      {issues?.value != null && (
        <Section title={ISSUES}>
          {issues.value.items.length === 0 ? (
            <Note text={NO_ISSUES} />
          ) : (
            issues.value.items.map((issue) => (
              <QueueRow
                key={issue.key}
                id={issue.key}
                title={`${issue.key}: ${issue.title}`}
                detail={issue.state}
                onHand={() => hand({ kind: "issue", place, connection: issues.value!.connection, key: issue.key, repo: issues.value!.repo })}
              />
            ))
          )}
        </Section>
      )}
      <Pressable testID="queue-refresh" accessibilityRole="button" onPress={() => setAttempt((count) => count + 1)} className="flex-row items-center gap-2 self-start rounded-md border border-border px-3 py-2">
        <Icon icon={icons.refresh} size="sm" />
        <Text className="text-foreground">{REFRESH}</Text>
      </Pressable>
    </ScrollView>
  )
}
