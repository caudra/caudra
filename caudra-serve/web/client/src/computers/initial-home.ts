import { z } from "zod"

import { computerRefusal, INITIAL_HOME_PROTOCOL, type ComputerRefusal, type TemplateCatalog } from "@/computers/api"
import { versionText } from "@/computers/templates"

export const MAX_FILE_BYTES = 64 * 1024
export const MAX_CHANGES = 300
const MAX_PATH_BYTES = 1024
const MAX_DEPTH = 32
const SEPARATOR = "/"
const BYTES_PER_CHARACTER_CHUNK = 0x8000
const ENCODER = new TextEncoder()
const NUL = 0

export const INITIAL_HOME = "Initial home"
export const INITIAL_HOME_DETAIL = "New computers get these files in /home/ubuntu. Updates leave existing home folders alone."
export const INITIAL_HOME_STOPPED = "Start the draft to edit the files new computers get in /home/ubuntu."
export const INITIAL_HOME_ADMIN = "You’re editing /etc/skel. Refresh to see changes made in the Admin terminal."
export const EDIT_INITIAL_HOME = "Edit Initial home"
export const VIEW_INITIAL_HOME = "View Initial home"
export const INITIAL_HOME_PUBLISH = "New computers get a copy of the sealed /etc/skel. Existing home folders stay as they are."
export const SYSTEM = "System"
export const SYSTEM_PUBLISH = "Software and settings, including changes made in the Admin terminal before sealing."
export const DRAFT_HOME_EXCLUDED = "The draft's own home folder."
export const INITIAL_HOME_SECRETS = "Check the system and /etc/skel for secrets before publishing. Even files excluded from the editor go to new computers."
export const VIEW = "View"
export const SEALED_READ = "Caudra reads a sealed system through a temporary offline computer, so it can take a few seconds."
export const READ_ONLY = "Read-only. A sealed system never changes."
export const READING_FILES = "Reading files…"
export const EMPTY_FOLDER = "This folder is empty."
export const FILES = "Files"
export const FOLDER = "Folder"
export const NEW_FILE = "New file"
export const NEW_FOLDER = "New folder"
export const UPLOAD = "Upload"
export const UPLOADING = "Uploading…"
export const IMPORT_FROM_DRAFT = "Import from draft /home"
export const REFRESH = "Refresh"
export const RENAME = "Rename or move…"
export const DELETE = "Delete"
export const DOWNLOAD = "Download"
export const EXECUTABLE = "Executable"
export const SAVE = "Save"
export const SAVING = "Saving…"
export const BACK_TO_FILES = "Back to files"
export const NO_FILE_OPEN = "Choose a file to open it."
export const NOT_TEXT = "This file is not UTF-8 text, so it can't be edited here. Download it to look at it."
export const HIDDEN = "Hidden"
export const EXCLUDED = "Excluded"
export const EXCLUDED_INITIAL = "Excluded from review and editing here. New computers still get it."
export const EXCLUDED_IMPORT = "Excluded from import."
export const DISCARD_EDITS = "Discard your changes?"
export const DISCARD = "Discard"
export const PATH = "Path"
export const PATH_HINT = "Relative to the home folder, such as /home/ubuntu. Change the folders to move it."
export const NAME = "Name"
export const CREATE = "Create"
export const MOVE = "Rename"
export const SKIP_EXISTING = "Skip existing"
export const REPLACE = "Replace"
export const CANCEL = "Cancel"
export const EMPTY_PATH = "Enter a path."
export const BAD_SEGMENT = "Each part of the path needs a name. Leave out ., .. and empty parts."
export const ABSOLUTE = "Enter a path relative to the home folder, without a leading /."
export const PATH_TOO_LONG = "Keep the path under 1024 bytes."
export const TOO_DEEP = "Keep the path under 32 folders deep."
export const TAKEN = "Something already has this path."
export const INTO_ITSELF = "A folder can't move into itself."

export const IMPORT_TITLE = "Import from the draft's home folder"
export const IMPORT_DETAIL = "Choose files and folders in the draft's own home folder. You review each change before Caudra copies anything."
export const REVIEW = "Review"
export const REVIEWING = "Reviewing…"
export const CHOOSE_MORE = "Change selection"
export const NOTHING_CHOSEN = "Choose at least one file or folder."
export const TOO_MANY = `Choose at most ${MAX_CHANGES} changes at a time.`
export const CONFLICT_DETAIL = "The Initial home already has this file. It stays as it is unless you choose Replace."
export const FOLDER_NEW = "New folder"
export const FOLDER_MERGED = "Already there. Caudra adds files to it and keeps the rest."
export const NEW = "New"
export const SKIP = "Skip"
export const COMPARE = "Compare"
export const HIDE = "Hide"
export const ACKNOWLEDGE = "I read the warnings and want to copy these files."
export const IMPORTING = "Copying…"
export const NOTHING_TO_IMPORT = "Nothing is chosen to copy."
export const ATTENTION = "Warnings and exclusions"
export const NO_DIFF = "One side of this file is not text, so it is not compared line by line."

export type HomeArea = "initial" | "draft"
const kinds = ["file", "directory", "excluded"] as const
const entrySchema = z.object({
  path: z.string(),
  kind: z.enum(kinds),
  size: z.number(),
  executable: z.boolean(),
  token: z.string(),
  warning: z.string().optional(),
})
const changeSchema = z.object({
  path: z.string(),
  kind: z.enum(["file", "directory"]),
  size: z.number(),
  source: z.string(),
  destination: z.string().nullable(),
  warning: z.string().optional(),
})
const inventorySchema = z.object({ entries: z.array(entrySchema) }).transform(({ entries }) => entries)
const contentSchema = z.object({ content: z.string() }).transform(({ content }) => decodeBase64(content))
const reviewSchema = z.object({ changes: z.array(changeSchema), exclusions: z.array(entrySchema).default([]) })

export type HomeEntry = z.infer<typeof entrySchema>
export type HomeChange = z.infer<typeof changeSchema>
export type HomeReview = z.infer<typeof reviewSchema>
export type HomeSource = { boot: number } | { system: number }
export type HomeScope = { template: string; revision: number } & HomeSource
type Located = Pick<HomeEntry, "path" | "token">

export type HomeAction =
  | { action: "list"; area: HomeArea }
  | { action: "read"; area: HomeArea; path: string; token: string }
  | { action: "write"; path: string; content: string; expected: string | null; executable: boolean }
  | { action: "mkdir"; path: string }
  | { action: "rename"; path: string; token: string; to: string }
  | { action: "remove"; path: string; token: string }
  | { action: "review"; paths: string[] }
  | { action: "import"; changes: HomeChange[] }

export interface InitialHome {
  list: (area: HomeArea) => Promise<HomeEntry[] | ComputerRefusal>
  read: (area: HomeArea, entry: Located) => Promise<Uint8Array | ComputerRefusal>
  write: (path: string, bytes: Uint8Array, expected: string | null, executable: boolean) => Promise<HomeEntry[] | ComputerRefusal>
  mkdir: (path: string) => Promise<HomeEntry[] | ComputerRefusal>
  rename: (entry: Located, to: string) => Promise<HomeEntry[] | ComputerRefusal>
  remove: (entry: Located) => Promise<HomeEntry[] | ComputerRefusal>
  review: (paths: string[]) => Promise<HomeReview | ComputerRefusal>
  import: (changes: HomeChange[]) => Promise<HomeEntry[] | ComputerRefusal>
}

export function hasInitialHome(catalog: TemplateCatalog | null): boolean {
  return catalog?.state === "ready" && catalog.initialHome
}

export function encodeBase64(bytes: Uint8Array): string {
  let binary = ""
  for (let start = 0; start < bytes.length; start += BYTES_PER_CHARACTER_CHUNK) binary += String.fromCharCode(...bytes.subarray(start, start + BYTES_PER_CHARACTER_CHUNK))
  return btoa(binary)
}

export function decodeBase64(text: string): Uint8Array {
  return Uint8Array.from(atob(text), (character) => character.charCodeAt(0))
}

export function encodeText(text: string): Uint8Array {
  return ENCODER.encode(text)
}

export function textOf(bytes: Uint8Array): string | null {
  if (bytes.includes(NUL)) return null
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(bytes)
  } catch {
    return null
  }
}

export function initialHomeOf(send: (body: object) => Promise<unknown>, scope: HomeScope): InitialHome {
  let queue: Promise<unknown> = Promise.resolve()
  const call = <S extends z.ZodType>(schema: S, action: HomeAction): Promise<z.output<S> | ComputerRefusal> => {
    const run = async () => {
      try {
        return schema.parse(await send({ protocol: INITIAL_HOME_PROTOCOL, ...scope, ...action }))
      } catch (error) {
        return computerRefusal(error)
      }
    }
    if (!("system" in scope)) return run()
    const queued = queue.then(run)
    queue = queued
    return queued
  }
  return {
    list: (area) => call(inventorySchema, { action: "list", area }),
    read: (area, { path, token }) => call(contentSchema, { action: "read", area, path, token }),
    write: (path, bytes, expected, executable) => call(inventorySchema, { action: "write", path, content: encodeBase64(bytes), expected, executable }),
    mkdir: (path) => call(inventorySchema, { action: "mkdir", path }),
    rename: ({ path, token }, to) => call(inventorySchema, { action: "rename", path, token, to }),
    remove: ({ path, token }) => call(inventorySchema, { action: "remove", path, token }),
    review: (paths) => call(reviewSchema, { action: "review", paths }),
    import: (changes) => call(inventorySchema, { action: "import", changes }),
  }
}

export function nameOf(path: string): string {
  return path.slice(path.lastIndexOf(SEPARATOR) + 1)
}

export function parentOf(path: string): string {
  const end = path.lastIndexOf(SEPARATOR)
  return end < 0 ? "" : path.slice(0, end)
}

export function childPath(folder: string, name: string): string {
  return folder === "" ? name : `${folder}${SEPARATOR}${name}`
}

export function isHidden(path: string): boolean {
  return nameOf(path).startsWith(".")
}

export function isWithin(path: string, folder: string): boolean {
  return folder === "" || path.startsWith(`${folder}${SEPARATOR}`)
}

export function childrenOf<T extends { path: string; kind: string }>(entries: T[], folder: string): T[] {
  return entries
    .filter((entry) => parentOf(entry.path) === folder)
    .sort((a, b) => Number(b.kind === "directory") - Number(a.kind === "directory") || nameOf(a.path).localeCompare(nameOf(b.path)))
}

export function foldersOf(folder: string): { name: string; path: string }[] {
  if (folder === "") return []
  const parts = folder.split(SEPARATOR)
  return parts.map((name, index) => ({ name, path: parts.slice(0, index + 1).join(SEPARATOR) }))
}

export function nearestFolder(entries: HomeEntry[], folder: string): string {
  let shown = folder
  while (shown !== "" && !entries.some((entry) => entry.path === shown && entry.kind === "directory")) shown = parentOf(shown)
  return shown
}

export function pathProblem(path: string, entries: Pick<HomeEntry, "path">[], current?: string): string | null {
  if (path === "") return EMPTY_PATH
  if (path.startsWith(SEPARATOR)) return ABSOLUTE
  const parts = path.split(SEPARATOR)
  if (parts.some((part) => part === "" || part === "." || part === "..")) return BAD_SEGMENT
  if (ENCODER.encode(path).length > MAX_PATH_BYTES) return PATH_TOO_LONG
  if (parts.length > MAX_DEPTH) return TOO_DEEP
  if (current !== undefined && path !== current && isWithin(path, current)) return INTO_ITSELF
  if (path !== current && entries.some((entry) => entry.path === path)) return TAKEN
  return null
}

export function isConflict(change: HomeChange): boolean {
  return change.kind === "file" && change.destination !== null
}

export function defaultPicks(changes: HomeChange[]): Set<string> {
  return new Set(changes.filter((change) => change.kind === "file" && !isConflict(change)).map((change) => change.path))
}

export function importedChanges(changes: HomeChange[], picks: ReadonlySet<string>): HomeChange[] {
  const files = changes.filter((change) => change.kind === "file" && picks.has(change.path))
  const needed = (folder: HomeChange) =>
    files.some((file) => isWithin(file.path, folder.path)) ||
    (folder.destination === null && !changes.some((change) => change.kind === "file" && isWithin(change.path, folder.path)))
  return changes.filter((change) => (change.kind === "file" ? picks.has(change.path) : needed(change)))
}

export function attentionOf(entries: HomeEntry[]): HomeEntry[] {
  return entries.filter((entry) => entry.kind === "excluded" || entry.warning !== undefined)
}

export function sealedSummary(entries: HomeEntry[]): string {
  const files = entries.filter((entry) => entry.kind === "file").length
  const excluded = entries.filter((entry) => entry.kind === "excluded").length
  const warnings = attentionOf(entries).length - excluded
  return `${files} ${files === 1 ? "file" : "files"} listed · ${warnings} ${warnings === 1 ? "warning" : "warnings"} · ${excluded} excluded from review`
}

export function attentionText(count: number): string {
  return count === 1 ? "1 item has a warning or is excluded" : `${count} items have warnings or are excluded`
}

export function oversized(files: { name: string; size: number }[]): string[] {
  return files.filter((file) => file.size > MAX_FILE_BYTES).map((file) => file.name)
}

export function tooLarge(names: string[]): string {
  return `${names.join(", ")} ${names.length === 1 ? "is" : "are"} over 64 KiB, the most one file here can hold.`
}

export function initialHomeTitle(template: string): string {
  return `Initial home of ${template}`
}

export function systemHomeTitle(template: string, version: number | null): string {
  return version === null ? `${initialHomeTitle(template)}, candidate` : `${initialHomeTitle(template)} ${versionText(version)}`
}

export function deleteTitle(path: string): string {
  return `Delete ${path}?`
}

export function deleteDetail(kind: HomeEntry["kind"]): string {
  const what = kind === "directory" ? "the folder and everything in it" : "the file"
  return `Caudra deletes ${what} from the draft's Initial home. Published versions keep their copy.`
}

export function discardDetail(path: string): string {
  return `Your unsaved changes to ${path} will be lost.`
}

export function replaceTitle(count: number): string {
  return count === 1 ? "Replace 1 file?" : `Replace ${count} files?`
}

export function replaceDetail(names: string[]): string {
  return `The Initial home already has ${names.join(", ")}. Replace overwrites ${names.length === 1 ? "it" : "them"}, and Skip existing uploads the rest.`
}

export function blockedUpload(names: string[]): string {
  return `${names.join(", ")} ${names.length === 1 ? "has" : "have"} the name of a folder or an excluded file, so Caudra skipped ${names.length === 1 ? "it" : "them"}.`
}

export function savedText(path: string): string {
  return `Saved ${path}.`
}

export function uploadedText(count: number): string {
  return count === 1 ? "Uploaded 1 file." : `Uploaded ${count} files.`
}

export function importedText(count: number): string {
  return count === 1 ? "Copied 1 item into the Initial home." : `Copied ${count} items into the Initial home.`
}

export function chosenText(count: number): string {
  return count === 1 ? "1 chosen" : `${count} chosen`
}

export function reviewSummary(changes: HomeChange[]): string {
  const files = changes.filter((change) => change.kind === "file")
  const conflicts = files.filter(isConflict).length
  const fresh = files.length - conflicts
  return `${fresh} new ${fresh === 1 ? "file" : "files"}, ${conflicts} already in the Initial home`
}

export function importLabel(count: number): string {
  return count === 1 ? "Copy 1 item" : `Copy ${count} items`
}

export function entryLabel(entry: Pick<HomeEntry, "path">): string {
  return `Actions for ${entry.path}`
}
