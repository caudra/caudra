import { SpaceSelect } from "#web/spaces/parts"
import { ALL_SPACES, type SpaceId } from "@/spaces/api"
import { divided } from "@/spaces/model"
import { useApp } from "@/store"

export const SPACE = "Space"
export const GROUP_SPACE = "The group takes posts on topics of this space."
export const TOKEN_SPACE = "The token reaches names and topics of this space."
export const AGENT_SPACE = "The agent gets the space of its folder's project. On another machine it gets General."
export const TOPIC_SPACE = "A new topic belongs to General."
export const BROADCAST_SPACE = "Everyone in General accepting broadcasts"

/** Whether there are spaces to choose between. */
export const useDivided = () => useApp(({ spaces }) => spaces !== null && divided(spaces))

/** Says which space something new gets where nobody picks one, once there are several. */
export function SpaceNote({ text, testId }: { text: string; testId: string }) {
  return useDivided() && <p className="text-xs text-muted-foreground" data-testid={testId}>{text}</p>
}

/** Picks the space of something new, once there are spaces to choose between. */
export function SpaceField({ value, onChange, hint, testId }: { value: SpaceId; onChange: (space: SpaceId) => void; hint: string; testId: string }) {
  const spaces = useApp((state) => state.spaces)
  if (spaces === null || !divided(spaces)) return null
  return <SpaceSelect label={SPACE} value={value} onChange={onChange} spaces={spaces.spaces.filter(({ id }) => id !== ALL_SPACES)} hint={hint} problem={null} testId={testId} />
}
