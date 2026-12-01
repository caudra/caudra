import { DEVICE_TOKEN, SignedOut, UNAUTHORIZED, type Fetch, type TokenStorage } from "@/store/shell"

export type Send = (path: string, init?: RequestInit) => Promise<Response>

const JSON_TYPE = "application/json"
const decoder = new TextDecoder()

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
 * said nothing. With `refusalBytes`, a refusal is read no further than that
 * many bytes, and one that says more gives only its status. */
export function signedIn(fetch: Fetch, storage: TokenStorage, refusalBytes?: number): Send {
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
      const text = (await refusalText(response, refusalBytes)).trim()
      const body = said(text, response)
      if (body !== null) throw new Refused(body.error.trim(), response.status, body)
      throw new Refused(text || `${response.status} ${response.statusText}`, response.status)
    }
    return response
  }
}

/** What the body of the refusal `response` says, or nothing once it runs past `limit` bytes. */
async function refusalText(response: Response, limit?: number): Promise<string> {
  if (limit === undefined) return response.text()
  const bytes = await bodyWithin(response, limit)
  return bytes === null ? "" : decoder.decode(bytes)
}

/** The body of `response`, or null once it runs past `limit` bytes, where the read stops. */
export async function bodyWithin(response: Response, limit: number): Promise<Uint8Array | null> {
  const reader = response.body?.getReader()
  if (!reader) return new Uint8Array(0)
  const chunks: Uint8Array[] = []
  let length = 0
  try {
    for (let read = await reader.read(); !read.done; read = await reader.read()) {
      length += read.value.byteLength
      if (length > limit) return null
      chunks.push(read.value)
    }
  } finally {
    reader.cancel().catch(() => undefined)
  }
  const bytes = new Uint8Array(length)
  let offset = 0
  for (const chunk of chunks) {
    bytes.set(chunk, offset)
    offset += chunk.byteLength
  }
  return bytes
}
