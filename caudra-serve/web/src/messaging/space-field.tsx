import { divided } from "@/spaces/model"
import { useApp } from "@/store"

export const GROUP_SPACE = "The group takes posts on topics of this space."
export const TOKEN_SPACE = "The token reaches names and topics of this space."
export const BROADCAST_SPACE = "Everyone in General accepting broadcasts"

/** Whether there are spaces to choose between. */
export const useDivided = () => useApp(({ spaces }) => spaces !== null && divided(spaces))
