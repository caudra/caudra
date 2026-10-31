import type { SessionRoute } from "@/store"

const SESSION_PREFIX = "/sessions/"

/** The open session lives in the address, `/sessions/<id>`, so a reload
 * reopens it and the link opens it in another tab. The address names only
 * the session: where it runs comes from the server, so a link cannot choose
 * the directory a session loads in. */
export function parseSessionPath(pathname: string): string | null {
  if (!pathname.startsWith(SESSION_PREFIX)) {
    return null
  }
  const sessionId = decodeURIComponent(pathname.slice(SESSION_PREFIX.length))
  return sessionId === "" ? null : sessionId
}

export function sessionPath(sessionId: string): string {
  return `${SESSION_PREFIX}${encodeURIComponent(sessionId)}`
}

/** The part of the window the route reads and writes. */
export interface AddressBar {
  location: { pathname: string }
  history: { replaceState: (data: null, unused: string, url: string) => void }
}

export function locationRoute(bar: AddressBar = window): SessionRoute {
  return {
    read: () => parseSessionPath(bar.location.pathname),
    write: (sessionId) => bar.history.replaceState(null, "", sessionPath(sessionId)),
  }
}
