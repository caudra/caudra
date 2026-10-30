import { DEVICE_TOKEN, SignedOut, UNAUTHORIZED, type Fetch, type TokenStorage } from "@/store/shell"

export type Send = (path: string, init?: RequestInit) => Promise<Response>

/** A request the server refused: what it said, and the status it gave. */
export class Refused extends Error {
  readonly status: number

  constructor(message: string, status: number) {
    super(message)
    this.status = status
  }
}

/** Sends requests as the signed-in browser. A 401 throws `SignedOut`, and
 * any other refusal `Refused`, with what the server said, its status when it
 * said nothing. */
export function signedIn(fetch: Fetch, storage: TokenStorage): Send {
  return async (path, init = {}) => {
    const token = storage.getItem(DEVICE_TOKEN)
    const headers = new Headers(init.headers)
    if (token) {
      headers.set("Authorization", `Bearer ${token}`)
    }
    const response = await fetch(path, { ...init, headers })
    if (response.status === UNAUTHORIZED) {
      throw new SignedOut()
    }
    if (!response.ok) {
      const said = (await response.text()).trim()
      throw new Refused(said || `${response.status} ${response.statusText}`, response.status)
    }
    return response
  }
}
