import { expect, test } from "bun:test"

import { followInboxRequests, OPEN_INBOX_MESSAGE, OPEN_INBOX_PAGE, openedForInbox } from "#web/push/open-inbox"

test.each([
  [new URL(OPEN_INBOX_PAGE, "https://hub.test").search, true],
  ["?panel=chat", false],
  ["", false],
])("a page opened at %p shows the inbox: %p", (search, opened) => {
  expect(openedForInbox(search)).toBe(opened)
})

test("an open page shows the inbox each time the service worker asks, until it stops following", () => {
  const worker = new EventTarget()
  let opened = 0
  const stop = followInboxRequests(worker, () => opened++)

  worker.dispatchEvent(new MessageEvent("message", { data: OPEN_INBOX_MESSAGE }))
  worker.dispatchEvent(new MessageEvent("message", { data: "other" }))
  stop()
  worker.dispatchEvent(new MessageEvent("message", { data: OPEN_INBOX_MESSAGE }))

  expect(opened).toBe(1)
})
