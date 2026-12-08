import type { DraftFile } from "@/headless/use-library-editor"
import { downloadBlob } from "#web/media/client"

const CHUNK = 0x8000
const NUL = 0
const strict = new TextDecoder("utf-8", { fatal: true })

export function base64Of(bytes: Uint8Array): string {
  let binary = ""
  for (let start = 0; start < bytes.length; start += CHUNK) binary += String.fromCharCode(...bytes.subarray(start, start + CHUNK))
  return btoa(binary)
}

export const bytesOf = (base64: string) => Uint8Array.from(atob(base64), (character) => character.charCodeAt(0))

/** An uploaded file as the editor keeps it: UTF-8 text without NUL as text, anything else in base64. */
export async function uploaded(file: Blob): Promise<{ content: string; binary: boolean }> {
  const bytes = new Uint8Array(await file.arrayBuffer())
  if (!bytes.includes(NUL)) {
    try {
      return { content: strict.decode(bytes), binary: false }
    } catch {
      // Not UTF-8, so it is kept as binary.
    }
  }
  return { content: base64Of(bytes), binary: true }
}

/** Saves `file` as the browser downloads it, named by the last part of its path. */
export function download(file: DraftFile) {
  const body = file.binary ? bytesOf(file.content) : file.content
  downloadBlob(new Blob([body]), file.path.split("/").at(-1) ?? file.path)
}
