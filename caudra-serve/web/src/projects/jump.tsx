import { createContext, useContext, type ReactNode } from "react"

import { focusedSession, scopeKey, type CenterTab } from "@/center/model"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import type { NodeId } from "@/lib/node"
import { useLeaveSession, useOpenSession, usePanel } from "#web/router"
import { StoreContext } from "@/store"

/** Where a link to what blocks a close or a removal goes: a session, or a
 * tab, which opens beside `cwd` when no layout holds it. */
export type Jump = { kind: "session"; id: string } | { kind: "tab"; tab: CenterTab & { node: NodeId }; cwd?: string }

/** Shows the session of the focused chat of the layout shown, else none. */
export function useFollowLayout(): () => void {
  const store = useContext(StoreContext)!
  const leaveSession = useLeaveSession()
  const openSession = useOpenSession()
  return () => {
    const focused = focusedSession(store.getState().center)
    if (focused === null) leaveSession()
    else openSession(focused)
  }
}

/** Shows a jump's session or tab, picking the row that holds it when the
 * row picked does not. */
export function useJump(): (jump: Jump) => void {
  const store = useContext(StoreContext)!
  const openSession = useOpenSession()
  const follow = useFollowLayout()
  const phone = usePhoneLayout()
  const { setPanel } = usePanel()
  return (jump) => {
    if (jump.kind === "session") return openSession(jump.id)
    const before = scopeKey(store.getState().group)
    store.getState().revealCenterTab(jump.tab, jump.cwd)
    if (scopeKey(store.getState().group) !== before) follow()
    else if (phone) setPanel("chat")
  }
}

/** What a pick also does where the project tree is shown, as closing what holds it. */
export const PickedContext = createContext<() => void>(() => undefined)

/** A name that shows what it names, after `onJump`, which closes what holds it. */
export function JumpLink({ jump, children, title, onJump }: { jump: Jump; children: ReactNode; title?: string; onJump?: () => void }) {
  const go = useJump()
  const picked = useContext(PickedContext)
  return (
    <button
      type="button"
      title={title}
      className="inline max-w-full truncate text-left underline-offset-2 hover:underline focus-visible:rounded-sm focus-visible:underline focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
      data-testid="jump"
      onClick={() => {
        onJump?.()
        go(jump)
        picked()
      }}
    >
      {children}
    </button>
  )
}
