/** Room between the view's top and the row the view starts at: the first row, a held prompt, a
 * turn or a find hit. */
export const LIST_TOP_PX = 16
export const AT_END_PX = 2
/** How long after the reader's input a scroll still counts as theirs. */
export const SCROLL_INPUT_MS = 250
/** What takes a released view back to the end. */
export const JUMP_TO_LATEST = "Jump to latest"

/** Whether the view keeps to the transcript's end or stays where the reader put it. */
export type FollowMode = "following" | "released"

/** A place in the transcript: a row, and how far its top is below the view's. */
export interface ReadingPosition {
  row: string
  offset: number
}

export interface FollowState {
  mode: FollowMode
  /** The prompt a local send holds near the top of the view while what follows it still fits. */
  anchor: string | null
  /** What arrived since the reader let go: rows added, and whether rows already there grew. */
  unseen: { rows: number; grew: boolean }
  /** Where the reader was when the view last closed, to open there again. */
  position: ReadingPosition | null
}

export type FollowEvent =
  /** The reader moved toward earlier rows: a wheel up, a touch drag, a scroll key, the scrollbar. */
  | { type: "released" }
  /** The reader asked for the end: the jump button, the End key, or scrolling back to the end. */
  | { type: "resumed" }
  /** This page sent the prompt `row`. */
  | { type: "sent"; row: string }
  | { type: "activity"; rows: number; grew: boolean }
  /** What follows the held prompt no longer fits under it, so nothing holds it. */
  | { type: "filled" }
  | { type: "closed"; position: ReadingPosition | null }
  /** What happens around the reader without their doing, none of which moves them. */
  | { type: "completed" }
  | { type: "resized" }
  | { type: "media-loaded" }
  | { type: "clamped" }

const NOTHING_UNSEEN: FollowState["unseen"] = { rows: 0, grew: false }

export const FOLLOWING: FollowState = { mode: "following", anchor: null, unseen: NOTHING_UNSEEN, position: null }

/** Only the reader lets go of the end, and only the reader or a prompt they
 * send takes it up again. A turn that completes, a view that resizes, media
 * that loads, and a list that clamps its offset all leave the state as it is. */
export function follow(state: FollowState, event: FollowEvent): FollowState {
  switch (event.type) {
    case "released":
      return state.mode === "released" ? state : { ...state, mode: "released" }
    case "resumed":
      return state.mode === "following" && state.unseen === NOTHING_UNSEEN && state.position === null
        ? state
        : { ...state, mode: "following", unseen: NOTHING_UNSEEN, position: null }
    case "sent":
      return { mode: "following", anchor: event.row, unseen: NOTHING_UNSEEN, position: null }
    case "activity": {
      if (state.mode === "following") return state
      const rows = state.unseen.rows + Math.max(0, event.rows)
      const grew = state.unseen.grew || event.grew
      return rows === state.unseen.rows && grew === state.unseen.grew ? state : { ...state, unseen: { rows, grew } }
    }
    case "filled":
      return state.anchor === null ? state : { ...state, anchor: null }
    case "closed":
      return state.mode === "following" ? state : { ...state, position: event.position }
    case "completed":
    case "resized":
    case "media-loaded":
    case "clamped":
      return state
  }
}

/** What the jump button says arrived while the reader was away, if anything did. */
export function unseenLabel({ unseen }: FollowState): string | null {
  if (unseen.rows > 0) return `${unseen.rows} new`
  return unseen.grew ? "new activity" : null
}
