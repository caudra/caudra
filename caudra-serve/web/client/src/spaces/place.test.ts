import { expect, test } from "bun:test"

import type { SessionStatus } from "@/events/stream"
import type { ListedSession } from "@/sessions/api"
import { GENERAL, type SpaceId, type SpacesView } from "@/spaces/api"
import { bareMemberships, scopedMemberships, scopedName, splitName } from "@/spaces/names"
import { pickedName, readNames, sharingSpace } from "@/spaces/place"
import { CLIENT, NEW_SPACE, RELEASE, TEST_SPACES, TWO_RELEASES } from "@/test/spaces"

const ID = "s1"
const TOPIC = "ci.failures"
const GONE = "spc_01kd0000000000000000000009"
const ITS_SPACE = "its space"
const ONLY_GENERAL: SpacesView = { ...TEST_SPACES, spaces: TEST_SPACES.spaces.slice(0, 2) }

const working = (space?: SpaceId | null): SessionStatus => ({ session: ID, state: "working", holder: "server", subagents: [], more: 0, ...(space !== undefined && { space }) })
const row = (space: SpaceId): ListedSession => ({ id: ID, cwd: "/work", title: null, name: ID, space })

test.each<[string, SpacesView | null, SessionStatus | null, ListedSession | null, string | null]>([
  ["the space of its status", TEST_SPACES, working(RELEASE), row(CLIENT), "Release"],
  ["the space of its row while it has no status", TEST_SPACES, null, row(CLIENT), "Client"],
  ["the path of a space whose name another has too", TWO_RELEASES, working(RELEASE), null, "Caudra/Release"],
  ["General while its status names no space", TEST_SPACES, working(), null, "General"],
  ["an unnamed space while nothing tells which it is", TEST_SPACES, null, null, ITS_SPACE],
  ["an unnamed space while the page does not hold its space", TEST_SPACES, working(GONE), null, ITS_SPACE],
  ["no space while nobody decided it", TEST_SPACES, working(null), null, null],
  ["no space while General is the only one", ONLY_GENERAL, working(), null, null],
  ["no space before the spaces are read", null, working(RELEASE), null, null],
])("what a session keeps for others is said to be shared in %s", (_, spaces, status, known, expected) => {
  expect(sharingSpace({ spaces, statuses: status ? { [ID]: status } : {}, known: known ? { [ID]: known } : {} }, ID)).toBe(expected)
})

test("the picked space has a name once the spaces are read, and its path where another has that name", () => {
  expect([null, TEST_SPACES, TWO_RELEASES].map((spaces) => pickedName({ space: RELEASE, spaces }))).toEqual([null, "Release", "Caudra/Release"])
})

test("a name of a space tells it from the same name elsewhere, and one of General stays as it is", () => {
  expect([GENERAL, RELEASE].map((space) => scopedName(space, TOPIC))).toEqual([TOPIC, `${RELEASE}/${TOPIC}`])
  expect([TOPIC, `${RELEASE}/${TOPIC}`].map(splitName)).toEqual([{ space: GENERAL, name: TOPIC }, { space: RELEASE, name: TOPIC }])
})

test("memberships come back as the hub sent them, those it left out included", () => {
  const sent = { topics: [TOPIC], broadcasts: true }
  const scoped = scopedMemberships(sent, RELEASE)
  expect(scoped).toEqual({ topics: [`${RELEASE}/${TOPIC}`], broadcasts: true })
  expect(bareMemberships(scoped)).toEqual(sent)
})

test.each<[string, string, string]>([
  ["the space of each name that has one", `Topic ${RELEASE}/${TOPIC}, ${CLIENT}/jobs`, `Topic Release · ${TOPIC}, Client · jobs`],
  ["no space for a name of General", `Topic ${TOPIC}`, `Topic ${TOPIC}`],
  ["no ID of a space the page does not hold", `${GONE}/${TOPIC}`, TOPIC],
])("a text reads %s", (_, text, expected) => {
  expect(readNames(TEST_SPACES, text)).toBe(expected)
})

test("a text tells the spaces of one name apart", () => {
  expect(readNames(TWO_RELEASES, `${RELEASE}/${TOPIC}, ${NEW_SPACE}/${TOPIC}`)).toBe(`Caudra/Release · ${TOPIC}, Client/Release · ${TOPIC}`)
})
