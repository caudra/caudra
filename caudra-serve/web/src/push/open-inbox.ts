/** What the service worker tells an open page to show the inbox. */
export const OPEN_INBOX_MESSAGE = "caudra:open-inbox"
const OPEN_PARAMETER = "open"
const INBOX = "inbox"
/** Where the service worker opens a page that shows the inbox. */
export const OPEN_INBOX_PAGE = `/?${OPEN_PARAMETER}=${INBOX}`

type Worker = Pick<ServiceWorkerContainer, "addEventListener" | "removeEventListener">

/** Whether the page was opened to show the inbox, from its address's `search`. */
export function openedForInbox(search: string): boolean {
  return new URLSearchParams(search).get(OPEN_PARAMETER) === INBOX
}

/** Calls `open` each time the service worker asks the page to show the inbox,
 * until the returned function stops it. */
export function followInboxRequests(worker: Worker | undefined, open: () => void): () => void {
  const heard = (event: Event) => {
    if ((event as MessageEvent).data === OPEN_INBOX_MESSAGE) open()
  }
  worker?.addEventListener("message", heard)
  return () => worker?.removeEventListener("message", heard)
}
