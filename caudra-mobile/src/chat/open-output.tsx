import { useContext } from "react"

import { OPEN_OUTPUT, opensOutput } from "@/chat/shell-view"
import type { ToolCallState } from "@/chat/types"
import { OpenSheet, RowScopeContext } from "~/chat/sheets"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

/** A call of the rows around, by its id. */
type Called = { id: string; call: Pick<ToolCallState, "structured" | "toolName" | "execution"> }

/** Opens what the shell command `called` started prints, or null where no sheet can show it: no call, a call that
 * runs no command, or rows outside a session's chat, as a side answer's. */
export function useOpenOutput(called: Called | undefined): (() => void) | null {
  const scope = useContext(RowScopeContext)
  const open = useContext(OpenSheet)
  if (scope === null || called === undefined || !opensOutput(called.call)) return null
  return () => open({ kind: "shell", shell: { callId: called.id, lane: scope.lane ?? null } })
}

export function OpenOutputButton({ onPress }: { onPress: () => void }) {
  return <IconButton testID="open-shell" icon={icons.openOutput} size="sm" label={OPEN_OUTPUT} onPress={onPress} />
}
