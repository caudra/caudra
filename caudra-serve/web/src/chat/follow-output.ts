import { createContext } from "react"

/** Scrolls the transcript to its end while the reader follows it. Content
 * that commits later than the event that brought it calls this once it has. */
export const FollowOutput = createContext<() => void>(() => undefined)
export const ReleaseOutput = createContext<() => void>(() => undefined)
