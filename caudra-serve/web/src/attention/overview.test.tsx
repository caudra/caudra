import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"

import { OverviewSheet } from "#web/attention/overview"
import { AttentionProvider } from "#web/attention/provider"
import { SidebarProvider } from "#web/components/ui/sidebar"
import { click, flush, mount, testId, unmount } from "#web/test/spaces"
import type { HealthReason } from "@/apps/api"
import { APP, summary } from "@/apps/fixture"
import { reasonText } from "@/apps/text"
import type { ListedSession } from "@/sessions/api"
import type { SpaceId, SpacesView } from "@/spaces/api"
import type { AppState } from "@/store"
import { testNodeId } from "@/test/ids"
import { CLIENT, ONLY_GENERAL, RELEASE, spacesHub, testItem, testStatus, TWO_RELEASES } from "@/test/spaces"

const FOLDER = "/work/app"
const QUESTION = { blocked: "question" } as const
const UNBOUND: HealthReason = { kind: "unbound", role: "chat", service: "slack" }

const rowOf = (id: string, space?: SpaceId | null): ListedSession => ({ id, cwd: FOLDER, title: id, name: id, space })
const NESTED = rowOf("nested", RELEASE)
const ROWS = [NESTED, rowOf("old"), rowOf("undecided", null)]
/** Its status is all the page knows of it. */
const UNLISTED = "unlisted"
/** Only the hub's inbox tells of it. */
const ELSEWHERE = "elsewhere"

const open = mock<AppState["open"]>(() => undefined)

afterEach(() => {
  unmount()
  open.mockClear()
})

const entries = () => [...testId("needs-you-overview")!.querySelectorAll<HTMLElement>("section button")]

/** The overview of a hub with `view`, where five sessions ask something and an app of Client fails. */
async function overview(view: SpacesView = TWO_RELEASES) {
  const { store, router } = await mount(spacesHub({ view }), (
    <SidebarProvider>
      <AttentionProvider show={() => undefined} close={() => undefined} review={() => undefined}>
        <OverviewSheet filter={null} close={() => undefined} onCloseAutoFocus={() => undefined} />
      </AttentionProvider>
    </SidebarProvider>
  ))
  await act(async () => store.setState({
    connection: "online",
    open,
    known: Object.fromEntries(ROWS.map((row) => [row.id, row])),
    statuses: Object.fromEntries([...ROWS, { id: UNLISTED, space: CLIENT }].map(({ id, space }) => [id, testStatus(id, QUESTION, space)])),
    inboxSummary: { held: 0, commission: 0, commission_failed: 0, work_review: 0, budget: 0, approvals: [{ node: testNodeId("gpu"), session: ELSEWHERE, block: "question" }] },
    appsListing: [summary({ health: "failing", reasons: [UNBOUND] })],
    spaceItems: { revision: 1, items: [testItem("app", APP, APP, { home: CLIENT })] },
  }))
  await flush()
  return router
}

test.each<[string, SpacesView, string[]]>([
  ["names the space before the folder of a session and the reason of an app, where it is known", TWO_RELEASES, [`nestedCaudra/Release · ${FOLDER}`, `oldGeneral · ${FOLDER}`, `undecided${FOLDER}`, `${UNLISTED}Client`, ELSEWHERE, `${APP}Client · ${reasonText(UNBOUND).title}`]],
  ["names no space while there is only General", ONLY_GENERAL, [`nested${FOLDER}`, `old${FOLDER}`, `undecided${FOLDER}`, UNLISTED, ELSEWHERE, `${APP}${reasonText(UNBOUND).title}`]],
])("each entry %s", async (_, view, said) => {
  await overview(view)
  expect(entries().map(({ firstElementChild }) => firstElementChild!.textContent).toSorted()).toEqual(said.toSorted())
})

test("an entry opens the chat of its session, or its address while no list held the session", async () => {
  const router = await overview()
  const entry = (id: string) => entries().find(({ textContent }) => textContent!.startsWith(id))!

  await click(entry(NESTED.id))
  expect([open.mock.calls, router.latestLocation.pathname]).toEqual([[[NESTED]], "/"])

  await click(entry(UNLISTED))
  expect([open.mock.calls.length, router.latestLocation.pathname]).toEqual([1, `/sessions/${UNLISTED}`])
})
