import { useEffect, useState } from "react"
import { router } from "expo-router"

import { nodeOf } from "@/lib/node"
import { sessionLabel } from "@/sessions/api"
import { needsUser, sessionAttention } from "@/sessions/organization"
import { BLOCKERS, nextBlocked } from "@/sessions/triage"
import { useOrganized } from "@/sessions/use-organized"
import { useTriage } from "@/sessions/use-triage"
import { useApp } from "@/store"
import { chatHref } from "~/navigation/routes"
import { Button } from "~/ui/button"
import { icons } from "~/ui/icons"
import { Notice, SCREEN_NOTICE } from "~/ui/notice"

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
  if (next === null) return <Notice testID="next-blocked-none" className={SCREEN_NOTICE} tone="success" text={ALL_ANSWERED} />
  const blocker = nextPill === null ? null : BLOCKERS[nextPill]
  return (
    <Notice testID="next-blocked" className={SCREEN_NOTICE} text={`${nextTitle}${blocker ? `${SEPARATOR}${blocker}` : ""}`}
      action={<Button testID="next-blocked-open" label={NEXT} icon={icons.forward} onPress={() => router.replace(chatHref(nodeOf(next), next.id))} />} />
  )
}
