import type { LucideIcon } from "lucide-react-native"
import { useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react"
import { ActivityIndicator, ScrollView, Text, View } from "react-native"
import { router, useFocusEffect } from "expo-router"

import { boardApi } from "@/board/api"
import type { WorktreeRef } from "@/center/model"
import { assignedIssues, issueSource, queueCards, type HandoffSource } from "@/dispatch/handoff"
import { StoreContext, useApp } from "@/store"
import { handoffHref } from "~/navigation/routes"
import { useRead } from "~/receipt/read"
import { Button } from "~/ui/button"
import { EmptyState } from "~/ui/empty-state"
import { Icon } from "~/ui/icon"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { Notice } from "~/ui/notice"

export const HAND_TO_CAUDRA = "Hand to Caudra"
export const NO_CARDS = "No open cards on this project's board."
export const NO_ISSUES = "No open issues."
export const INVALID_QUEUE_LINK = "This link does not name a checkout."
const CARDS = "Board"
const ISSUES = "Issues"
const REFRESH = "Refresh"
const START_HERE = "Start session"
const START_FRESH = "Start in new worktree"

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

function QueueRow({ id, title, detail, onHand }: { id: string; title: string; detail: string; onHand: () => void }) {
  return (
    <View className="flex-row items-center gap-2 rounded-md border border-border py-1 pl-3 pr-1">
      <View className="min-w-0 flex-1">
        <Text numberOfLines={2} className="text-foreground">{title}</Text>
        <Text numberOfLines={1} className="text-xs text-muted-foreground">{detail}</Text>
      </View>
      <IconButton testID={`hand-${id}`} icon={icons.newSession} label={`${HAND_TO_CAUDRA}: ${title}`} onPress={onHand} />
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
  const { node, worktree } = place
  const client = useMemo(() => store.getState().worktreeClient({ node, worktree }), [store, node, worktree])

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
  function hand(source: HandoffSource, fresh = false) {
    if (handing.current) return
    handing.current = true
    router.push(handoffHref(source, fresh))
  }

  return (
    <ScrollView testID="project-queue" className="flex-1" contentContainerClassName="gap-5 p-4">
      <Section title={CARDS} icon={icons.board}>
        {cards?.error !== undefined ? (
          <Notice tone="danger" text={cards.error} />
        ) : cards?.value == null ? (
          <ActivityIndicator testID="queue-loading" />
        ) : cards.value.cards.length === 0 ? (
          <EmptyState icon={icons.board} text={NO_CARDS} />
        ) : (
          cards.value.cards.map((card) => {
            const source: HandoffSource = { kind: "card", place, card: card.id }
            return <View key={card.id} className="gap-1 rounded-md border border-border p-3">
              <Text numberOfLines={2} className="text-foreground">{card.title}</Text>
              <Text className="text-xs text-muted-foreground">{lane(card.lane)}</Text>
              <View className="flex-row flex-wrap gap-2 pt-1">
                <IconButton testID={`hand-${card.id}`} icon={icons.newSession} chipLabel={START_HERE} label={`${START_HERE}: ${card.title}`} onPress={() => hand(source)} />
                <IconButton testID={`fresh-${card.id}`} icon={icons.changes} chipLabel={START_FRESH} label={`${START_FRESH}: ${card.title}`} onPress={() => hand(source, true)} />
              </View>
            </View>
          })
        )}
      </Section>
      {issuesError !== undefined && (
        <Section title={ISSUES} icon={icons.flag}>
          <Notice tone="danger" text={issuesError} />
        </Section>
      )}
      {issues?.value != null && (
        <Section title={ISSUES} icon={icons.flag}>
          {issues.value.items.length === 0 ? (
            <EmptyState icon={icons.flag} text={NO_ISSUES} />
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
      <View className="flex-row">
        <Button testID="queue-refresh" icon={icons.refresh} label={REFRESH} onPress={() => setAttempt((count) => count + 1)} />
      </View>
    </ScrollView>
  )
}
