import { Pressable, Text, View } from "react-native"
import { router } from "expo-router"

import { nodeOf } from "@/lib/node"
import { promptSnippet, sessionLabel, type ListedSession } from "@/sessions/api"
import { ATTENTION_LABELS, needsUser, sessionAttention } from "@/sessions/organization"
import { useApp } from "@/store"
import { chatHref } from "~/navigation/routes"

/** One session in the home list: its title, its latest prompt, and what it wants of the user. */
export function SessionRow({ session }: { session: ListedSession }) {
  const title = sessionLabel(session, useApp((state) => state.sessions[session.id]?.title))
  const pill = useApp((state) => sessionAttention(state, session.id))
  const snippet = promptSnippet(session, title)

  return (
    <Pressable
      testID={`session-${session.id}`}
      className="gap-1 border-b border-border px-4 py-3 active:bg-accent"
      onPress={() => router.push(chatHref(nodeOf(session), session.id))}
    >
      <View className="flex-row items-center gap-2">
        <Text numberOfLines={1} className="flex-1 text-base text-foreground">
          {title}
        </Text>
        {pill !== null && (
          <Text className={`rounded-md px-2 py-0.5 text-xs ${needsUser(pill) ? "bg-destructive text-white" : "bg-muted text-muted-foreground"}`}>
            {ATTENTION_LABELS[pill]}
          </Text>
        )}
      </View>
      {snippet !== null && (
        <Text numberOfLines={1} className="text-sm text-muted-foreground">
          {snippet}
        </Text>
      )}
    </Pressable>
  )
}
