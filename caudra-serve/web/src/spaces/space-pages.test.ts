import { expect, test } from "bun:test"

import { openList, pageAddress, pageNamed, SPACE_PAGES, spaceAddress, type SpacePageId } from "#web/spaces/space-pages"
import { ALL_SPACES, type SpaceId } from "@/spaces/api"
import { RELEASE } from "@/test/spaces"

test.each<[string, SpacePageId | null, SpaceId | null, boolean]>([
  ["/spaces", null, null, true],
  ["/spaces/", null, null, true],
  [`/spaces/${RELEASE}/memory`, "memory", RELEASE, true],
  [`/spaces/${RELEASE}/agents`, "agents", RELEASE, true],
  [`/spaces/${RELEASE}/activity`, "activity", RELEASE, true],
  [`/spaces/${ALL_SPACES}/limits`, "limits", null, true],
  ["/hub/memory", "memory", null, true],
  ["/hub/memory/notes/notes/today", "memory", null, false],
  ["/hub/messaging", "agents", null, true],
  ["/hub/computers/self/builder", "computers", null, false],
  ["/hub/apps/board", "apps", null, false],
  ["/hub/secrets", "secrets", null, true],
])("%s shows the page %p of the space %p, as a list: %p", (pathname, page, space, list) => {
  expect(spaceAddress(pathname)).toEqual({ page: page && pageNamed(page), space, list })
})

test.each(["/", "/sessions/ses_1", "/hub/projects", "/hub/memoryless", "/nodes/self/memory", "/app/board"])("%s shows no page of a space", (pathname) => {
  expect(spaceAddress(pathname)).toBeNull()
})

test("the address of each page leads back to it, for one space and for all of them", () => {
  for (const page of SPACE_PAGES) for (const space of [RELEASE, null]) expect(spaceAddress(pageAddress(page, space))).toEqual({ page, space, list: true })
})

test.each<[string, { view?: string; tab?: string }, { view?: string; tab?: string }]>([
  ["/hub/memory", { tab: "skills" }, { tab: "skills" }],
  ["/hub/messaging", {}, { view: undefined }],
  [`/spaces/${RELEASE}/agents`, {}, { view: "participants" }],
  [`/spaces/${RELEASE}/agents`, { view: "topics" }, { view: "topics" }],
  [`/spaces/${RELEASE}/limits`, { tab: "skills" }, {}],
])("%s with %j keeps %j when it shows another space", (pathname, search, kept) => {
  expect(openList(spaceAddress(pathname)!, search)).toEqual(kept)
})
