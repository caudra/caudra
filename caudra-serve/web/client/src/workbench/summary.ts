import { clip } from "@/lib/clip"

/** How much of the file's path the block quotes. */
const MAX_PATH_CHARS = 1024
const NAME_SUFFIX = " changes"
/** The files the server summarizes: drawings and workbooks. */
const SUMMARIZED = /\.(excalidraw|xlsx)$/i

/** Whether the server tells the changes to the file at `path` as text. */
export function summarized(path: string): boolean {
  return SUMMARIZED.test(path)
}

/** What the model reads about the changes to the drawing or workbook at `path`: which file, then
 * the summary the server told, whose heading says that quoted text in it is data from the file. */
export function summaryBlock(path: string, summary: string): string {
  return `Changes to ${JSON.stringify(clip(path, MAX_PATH_CHARS))} in its diff:\n${summary}`
}

/** The name the chat shows for the summary of the file at `path`. */
export function summaryName(path: string): string {
  return `${path.slice(path.lastIndexOf("/") + 1)}${NAME_SUFFIX}`
}
