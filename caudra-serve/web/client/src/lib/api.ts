import { DEVICE_TOKEN, SignedOut, UNAUTHORIZED, type Fetch, type TokenStorage } from "@/store/shell"

export type Send = (path: string, init?: RequestInit) => Promise<Response>

const JSON_TYPE = "application/json"

/** A request the server refused: what it said, the status it gave, and the
 * rest of a refusal it answered as JSON. */
export class Refused extends Error {
  readonly status: number
  readonly details?: unknown

  constructor(message: string, status: number, details?: unknown) {
    super(message)
    this.status = status
    this.details = details
  }
}

/** The JSON object a refusal answered with, when it names its message in `error`. */
function said(text: string, response: Response): { error: string } | null {
  if (!response.headers.get("Content-Type")?.startsWith(JSON_TYPE)) return null
  try {
    const body: unknown = JSON.parse(text)
    return typeof body === "object" && body !== null && "error" in body && typeof body.error === "string" ? (body as { error: string }) : null
  } catch {
    return null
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
    const response = await fetch(path, { ...init, headers, redirect: "error" })
    if (response.status === UNAUTHORIZED) {
      throw new SignedOut()
    }
    if (!response.ok) {
      const text = (await response.text()).trim()
      const body = said(text, response)
      if (body !== null) throw new Refused(body.error.trim(), response.status, body)
      throw new Refused(text || `${response.status} ${response.statusText}`, response.status)
    }
    return response
  }
}
