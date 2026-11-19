import { useEffect, useState } from "react"
import { Pressable, Text, View } from "react-native"
import { router } from "expo-router"

import { nodeOf } from "@/lib/node"
import { sessionLabel } from "@/sessions/api"
import { needsUser, sessionAttention } from "@/sessions/organization"
import { BLOCKERS, nextBlocked } from "@/sessions/triage"
import { useOrganized } from "@/sessions/use-organized"
import { useTriage } from "@/sessions/use-triage"
import { useApp } from "@/store"
import { chatHref } from "~/navigation/routes"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

export const ALL_ANSWERED = "Nothing else needs you."
const NEXT = "Next"
const SEPARATOR = " · "

/** Once the shown session needs the user no more, the next one that does,
 * or that none does. It shows only after the session waited while shown,
 * as after an answer here or on another device. */
export function NextBlocked({ sessionId }: { sessionId: string }) {
  const waiting = useApp((state) => needsUser(sessionAttention(state, sessionId)))
  const { needs } = useTriage(useOrganized())
  const next = nextBlocked(needs, sessionId)
  const nextPill = useApp((state) => (next === null ? null : sessionAttention(state, next.id)))
  const nextTitle = useApp((state) => (next === null ? null : sessionLabel(next, state.sessions[next.id]?.title)))
  const [waited, setWaited] = useState(false)

  useEffect(() => {
    if (waiting) setWaited(true)
  }, [waiting])

  if (!waited || waiting) return null
  if (next === null)
    return (
      <View testID="next-blocked-none" className="flex-row items-center gap-2 border-b border-border bg-muted px-4 py-2">
        <Icon icon={icons.approve} size="sm" className="text-primary" />
        <Text className="text-sm text-muted-foreground">{ALL_ANSWERED}</Text>
      </View>
    )
  const blocker = nextPill === null ? null : BLOCKERS[nextPill]
  return (
    <Pressable
      testID="next-blocked"
      accessibilityRole="button"
      onPress={() => router.replace(chatHref(nodeOf(next), next.id))}
      className="flex-row items-center gap-2 border-b border-border bg-muted px-4 py-2 active:bg-accent"
    >
      <Text numberOfLines={1} className="flex-1 text-sm text-foreground">
        {`${NEXT}: ${nextTitle}${blocker ? `${SEPARATOR}${blocker}` : ""}`}
      </Text>
    </Pressable>
  )
}
