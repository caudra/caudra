import { fileLinks, type FileRef } from "@/terminal/file-links"

const WEB_LINK = /^https?:\/\/\S+$/i

export type SelectedTarget = { url: string } | { file: FileRef } | null

/** Whether a link a terminal printed is a web page the browser may open. */
export function isWebLink(url: string): boolean {
  return WEB_LINK.test(url)
}

/** What selected terminal text opens: a web link or a file it names whole, around blanks. */
export function selectedTarget(text: string): SelectedTarget {
  const trimmed = text.trim()
  if (isWebLink(trimmed)) return { url: trimmed }
  const [found, ...others] = fileLinks(trimmed)
  if (found === undefined || others.length > 0 || found.start !== 0 || found.end !== trimmed.length) return null
  const { start: _start, end: _end, ...file } = found
  return { file }
}
