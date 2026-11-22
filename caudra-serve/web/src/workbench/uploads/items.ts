/** A file to upload and the worktree path it goes to. */
export type UploadFile = { path: string; file: File }
/** What an upload writes: its files, and the folders it holds with nothing in them. */
export type UploadSet = { files: UploadFile[]; folders: string[] }

/** `name` inside `folder`, where the worktree's root is "". */
export const joined = (folder: string, name: string) => folder ? `${folder}/${name}` : name

/** `directory` as a worktree path under `root`, "" for the root itself. Both are spelled with `/`, and `directory` lies within `root`. */
export const relativeTo = (root: string, directory: string) => directory === root ? "" : directory.slice(root.replace(/\/$/, "").length + 1)

/** `set` moved inside `folder`. */
export function inside(folder: string, set: UploadSet): UploadSet {
  return { files: set.files.map(({ path, file }) => ({ path: joined(folder, path), file })), folders: set.folders.map(path => joined(folder, path)) }
}

/** What was dropped in `folder`, of the uploaded `paths`: each file and each folder at its top, in the order first seen. */
export function droppedItems(folder: string, paths: readonly string[]): string[] {
  const start = folder ? folder.length + 1 : 0
  return [...new Set(paths.map(path => joined(folder, path.slice(start).split("/")[0]!)))]
}

/** Picked files inside `folder`, each under the folder it was picked in when a whole folder was picked. */
export function fromFiles(folder: string, files: Iterable<File>): UploadSet {
  return { files: [...files].map(file => ({ path: joined(folder, file.webkitRelativePath || file.name), file })), folders: [] }
}

/** What a drop of `transfer` holds, inside `folder`, its folders read to the bottom. Reads the
 * drop's entries before it first waits, as the browser empties them once the drop event ends. */
export async function fromDrop(folder: string, transfer: DataTransfer): Promise<UploadSet> {
  const entries = [...transfer.items].flatMap(item => item.kind === "file" ? [item.webkitGetAsEntry()] : []).filter(entry => entry !== null)
  if (entries.length === 0) return fromFiles(folder, transfer.files)
  const set: UploadSet = { files: [], folders: [] }
  await Promise.all(entries.map(entry => collect(entry, folder, set)))
  set.files.sort((a, b) => a.path.localeCompare(b.path))
  set.folders.sort()
  return set
}

async function collect(entry: FileSystemEntry, folder: string, set: UploadSet): Promise<void> {
  const path = joined(folder, entry.name)
  if (isFile(entry)) set.files.push({ path, file: await new Promise<File>((resolve, reject) => entry.file(resolve, reject)) })
  else if (isDirectory(entry)) {
    const children = await childrenOf(entry)
    if (children.length === 0) set.folders.push(path)
    await Promise.all(children.map(child => collect(child, path, set)))
  }
}

/** Every entry of `directory`, which the browser hands out a batch per read until one comes back empty. */
async function childrenOf(directory: FileSystemDirectoryEntry): Promise<FileSystemEntry[]> {
  const reader = directory.createReader()
  const children: FileSystemEntry[] = []
  for (;;) {
    const batch = await new Promise<FileSystemEntry[]>((resolve, reject) => reader.readEntries(resolve, reject))
    if (batch.length === 0) return children
    children.push(...batch)
  }
}

const isFile = (entry: FileSystemEntry): entry is FileSystemFileEntry => entry.isFile
const isDirectory = (entry: FileSystemEntry): entry is FileSystemDirectoryEntry => entry.isDirectory
