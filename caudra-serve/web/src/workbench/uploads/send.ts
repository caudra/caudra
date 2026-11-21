import { WorkbenchError } from "@/workbench/client"
import { errorSchema } from "@/workbench/schema"

const OCTET_STREAM = "application/octet-stream"
export const NETWORK_FAILED = "The connection failed"

/** A file on its way, which `abort` stops. */
export type Sending = { done: Promise<void>; abort: () => void }
export type Send = (url: string, authorization: string | null, file: File, progress: (sent: number) => void) => Sending

/** Sends `file` to `url` as the body of a `PUT`, telling `progress` how many bytes left so far.
 * An XMLHttpRequest, as `fetch` does not report an upload's progress. */
export const sendFile: Send = (url, authorization, file, progress) => {
  const request = new XMLHttpRequest()
  const done = new Promise<void>((resolve, reject) => {
    request.upload.onprogress = event => progress(event.loaded)
    request.onload = () => {
      if (request.status >= 200 && request.status < 300) return resolve()
      const refusal = errorSchema.safeParse(safeJson(request.responseText))
      reject(new WorkbenchError(request.status, refusal.success ? refusal.data.error : request.responseText || `${request.status} ${request.statusText}`))
    }
    request.onerror = () => reject(new Error(NETWORK_FAILED))
    request.onabort = () => reject(new DOMException("The upload was cancelled", "AbortError"))
  })
  request.open("PUT", url)
  if (authorization) request.setRequestHeader("Authorization", authorization)
  request.setRequestHeader("Content-Type", OCTET_STREAM)
  request.send(file)
  return { done, abort: () => request.abort() }
}

function safeJson(text: string): unknown {
  try { return JSON.parse(text) } catch { return null }
}
