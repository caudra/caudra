import { useState } from "react"
import type { ColorValue } from "react-native"
import { useStore } from "zustand"

import { errorMessage } from "@/lib/error-message"
import { followKey, TOO_MANY_TEXT, tooManyFollows, type Live } from "~/push/live"
import { usePush } from "~/push/provider"
import { nativeNotifier } from "~/servers/notifier"
import { icons } from "~/ui/icons"
import { HeaderAction } from "~/workbench/header-action"

export const FOLLOW = "Follow"
export const UNPIN = "Unpin"

function Toggle({ live, node, session, tint }: { live: Live; node: string; session: string; tint: ColorValue | undefined }) {
  const followed = useStore(live.followed, (held) => followKey(node, session) in held)
  const [busy, setBusy] = useState(false)

  async function toggle() {
    setBusy(true)
    try {
      await (followed ? live.unfollow(node, session) : live.follow(node, session))
    } catch (error) {
      nativeNotifier.error(tooManyFollows(error) ? TOO_MANY_TEXT : errorMessage(error))
    } finally {
      setBusy(false)
    }
  }

  return <HeaderAction testID="chat-follow" label={followed ? UNPIN : FOLLOW} icon={followed ? icons.unfollow : icons.follow} tint={tint} disabled={busy} onPress={() => void toggle()} />
}

/** Pins the session's live progress card, or unpins it. Shown only where the phone has a card and this server sends push. */
export function FollowAction({ server, node, session, tint }: { server: string; node: string; session: string; tint: ColorValue | undefined }) {
  const manager = usePush()
  const enabled = useStore(manager.registration(server).state, (state) => state.enabled === true)
  const live = manager.live(server)
  if (!live || !enabled) return null
  return <Toggle live={live} node={node} session={session} tint={tint} />
}
