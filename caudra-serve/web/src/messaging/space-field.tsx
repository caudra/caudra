import { divided } from "@/spaces/model"
import { useApp } from "@/store"

export const GROUP_SPACE = "The group takes posts on topics of this space."
export const TOKEN_SPACE = "The token reaches names and topics of this space."
export const AGENT_SPACE = "The agent gets the space of its folder's project. On another machine it gets General."
export const BROADCAST_SPACE = "Everyone in General accepting broadcasts"

/** Whether there are spaces to choose between. */
export const useDivided = () => useApp(({ spaces }) => spaces !== null && divided(spaces))

/** Says which space something new gets where nobody picks one, once there are several. */
export function SpaceNote({ text, testId }: { text: string; testId: string }) {
  return useDivided() && <p className="text-xs text-muted-foreground" data-testid={testId}>{text}</p>
}
