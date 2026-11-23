import type { NodeId } from "@/lib/node"
import { useApp } from "@/store"
import { Button } from "~/ui/button"
import { icons } from "~/ui/icons"
import { Notice, SCREEN_NOTICE } from "~/ui/notice"

const TRY_AGAIN = "Try again"

/** Why the chat did not load, with a way to open it again. */
export function LoadFailure({ failure, sessionId, node }: { failure: string; sessionId: string; node: NodeId }) {
  const open = useApp((state) => state.open)
  return (
    <Notice testID="chat-failure" className={SCREEN_NOTICE} tone="danger" text={failure}
      action={<Button testID="chat-retry" label={TRY_AGAIN} icon={icons.retry} onPress={() => open({ id: sessionId, title: null, cwd: null, node })} />} />
  )
}
