import { expect, test } from "bun:test"

import { follow, FOLLOWING, unseenLabel, type FollowEvent, type FollowState } from "#web/chat/follow"

const PROMPT = "user:1"
const POSITION = { row: "agent:7", offset: -12 }
const RELEASED: FollowState = follow(FOLLOWING, { type: "released" })
const AWAY: FollowState = follow(follow(RELEASED, { type: "activity", rows: 2, grew: true }), { type: "closed", position: POSITION })
const ANCHORED: FollowState = follow(FOLLOWING, { type: "sent", row: PROMPT })
/** What happens around the reader without their doing. */
const AMBIENT: FollowEvent[] = [{ type: "completed" }, { type: "resized" }, { type: "media-loaded" }, { type: "clamped" }]
const STATES: [string, FollowState][] = [["following", FOLLOWING], ["released", RELEASED], ["released with unseen rows", AWAY], ["anchored", ANCHORED]]

test("only the reader lets go of the end", () => {
  expect(RELEASED).toEqual({ ...FOLLOWING, mode: "released" })
  expect(follow(RELEASED, { type: "released" })).toBe(RELEASED)
  expect(follow(ANCHORED, { type: "released" })).toEqual({ ...ANCHORED, mode: "released" })
})

test.each(STATES.flatMap(([name, state]) => AMBIENT.map((event): [string, string, FollowState, FollowEvent] => [event.type, name, state, event])))(
  "%s never changes a view that is %s",
  (_, __, state, event) => {
    expect(follow(state, event)).toBe(state)
  }
)

test("activity changes nothing while following, and is counted while released", () => {
  const rows = follow(RELEASED, { type: "activity", rows: 2, grew: false })
  const more = follow(rows, { type: "activity", rows: 1, grew: true })

  expect(follow(FOLLOWING, { type: "activity", rows: 3, grew: true })).toBe(FOLLOWING)
  expect(follow(ANCHORED, { type: "activity", rows: 3, grew: true })).toBe(ANCHORED)
  expect(rows).toMatchObject({ mode: "released", unseen: { rows: 2, grew: false } })
  expect(more).toMatchObject({ mode: "released", unseen: { rows: 3, grew: true } })
  expect(follow(more, { type: "activity", rows: 0, grew: true })).toBe(more)
  expect(follow(more, { type: "activity", rows: -4, grew: false })).toBe(more)
})

test("growth inside rows already there counts as new activity, and added rows are named by their number", () => {
  expect(unseenLabel(RELEASED)).toBeNull()
  expect(unseenLabel(follow(RELEASED, { type: "activity", rows: 0, grew: true }))).toBe("new activity")
  expect(unseenLabel(follow(RELEASED, { type: "activity", rows: 2, grew: true }))).toBe("2 new")
})

test("asking for the end follows again and forgets what was unseen and where the reader was", () => {
  const resumed = follow(AWAY, { type: "resumed" })

  expect(resumed).toEqual(FOLLOWING)
  expect(follow(FOLLOWING, { type: "resumed" })).toBe(FOLLOWING)
  expect(follow(follow(ANCHORED, { type: "released" }), { type: "resumed" })).toEqual(ANCHORED)
})

test.each(STATES)("a prompt sent from this page follows again and is held at the top, from a view that is %s", (_, state) => {
  expect(follow(state, { type: "sent", row: PROMPT })).toEqual({ ...FOLLOWING, anchor: PROMPT })
})

test("a prompt is held only until what follows it fills the view", () => {
  expect(follow(ANCHORED, { type: "filled" })).toEqual(FOLLOWING)
  expect(follow(follow(ANCHORED, { type: "released" }), { type: "filled" })).toEqual(RELEASED)
  expect(follow(FOLLOWING, { type: "filled" })).toBe(FOLLOWING)
  expect(follow(AWAY, { type: "filled" })).toBe(AWAY)
})

test("a view that closes remembers where the reader was only if they had let go", () => {
  expect(follow(FOLLOWING, { type: "closed", position: POSITION })).toBe(FOLLOWING)
  expect(follow(ANCHORED, { type: "closed", position: POSITION })).toBe(ANCHORED)
  expect(follow(RELEASED, { type: "closed", position: POSITION })).toEqual({ ...RELEASED, position: POSITION })
  expect(follow(AWAY, { type: "closed", position: null }).position).toBeNull()
})
