import { expect, test } from "bun:test"

import type { SessionStatus } from "@/events/stream"
import { projectGroup, type Project } from "@/projects/api"
import type { ListedSession } from "@/sessions/api"
import { GENERAL, type SpaceId, type SpacesView } from "@/spaces/api"
import { bareMemberships, scopedMemberships, scopedName, splitName } from "@/spaces/names"
import { pickedHome, pickedName, readNames, sharingSpace } from "@/spaces/place"
import { PICKED_SPACE } from "@/spaces/text"
import { CLIENT, NEW_SPACE, ONLY_GENERAL, RELEASE, TEST_SPACES, testStatus, TWO_RELEASES } from "@/test/spaces"

const ID = "s1"
const TOPIC = "ci.failures"
const GONE = "spc_01kd0000000000000000000009"
const ITS_SPACE = "its space"

const working = (space?: SpaceId | null) => testStatus(ID, "working", space)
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

test("the picked project is at home in its first space, and in General while there is no other", () => {
  const project: Project = { id: "app", root: "/work/app", name: "app", worktrees: null, sessions: [], spaces: [CLIENT, RELEASE] }
  const homes = [TEST_SPACES, ONLY_GENERAL, null].map((spaces) => pickedHome({ group: projectGroup(project), space: null, spaces, projectTree: [project], nodeProjects: {} }))
  expect(homes).toEqual([CLIENT, GENERAL, GENERAL])
})

test("the picked space goes by its name, by its path where another has that name, and by none of its own while the page does not hold it", () => {
  expect([TEST_SPACES, TWO_RELEASES, ONLY_GENERAL, null].map((spaces) => pickedName({ space: RELEASE, spaces }))).toEqual(["Release", "Caudra/Release", PICKED_SPACE, PICKED_SPACE])
  expect(pickedName({ space: null, spaces: null })).toBeNull()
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

test.each<[string, SpacesView | null, string, string]>([
  ["the space of each name that has one", TEST_SPACES, `Topic ${RELEASE}/${TOPIC}, ${CLIENT}/jobs`, `Topic Release · ${TOPIC}, Client · jobs`],
  ["the paths of two spaces of one name", TWO_RELEASES, `${RELEASE}/${TOPIC}, ${NEW_SPACE}/${TOPIC}`, `Caudra/Release · ${TOPIC}, Client/Release · ${TOPIC}`],
  ["no space for a name of General", TEST_SPACES, `Topic ${TOPIC}`, `Topic ${TOPIC}`],
  ["the ID of a space the page does not hold", TEST_SPACES, `${GONE}/${TOPIC}`, `${GONE}/${TOPIC}`],
  ["the ID of every space before they are read", null, `${RELEASE}/${TOPIC}`, `${RELEASE}/${TOPIC}`],
])("a text reads %s", (_, spaces, text, expected) => {
  expect(readNames(spaces, text)).toBe(expected)
})
