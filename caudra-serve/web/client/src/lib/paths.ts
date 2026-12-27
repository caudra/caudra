/** The last part of a directory, which names its project. */
export function baseName(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).at(-1) ?? path
}

/** The separator of `path`: a backslash in a Windows path, else a slash. */
function separatorOf(path: string): string {
  return /^[A-Za-z]:\\/.test(path) ? "\\" : "/"
}

/** Each folder from the top of absolute `path` down to `path` itself. */
export function folderCrumbs(path: string): { name: string; path: string }[] {
  const separator = separatorOf(path)
  const [first, ...rest] = path.split(separator).filter(Boolean)
  if (first === undefined) return [{ name: separator, path: separator }]
  const top = separator === "/" ? "/" : `${first}\\`
  const names = separator === "/" ? [first, ...rest] : rest
  const crumbs = [{ name: top, path: top }]
  for (const name of names) crumbs.push({ name, path: childPath(crumbs.at(-1)!.path, name) })
  return crumbs
}

/** The folder `name` inside absolute `parent`. */
export function childPath(parent: string, name: string): string {
  const separator = separatorOf(parent)
  return parent.endsWith(separator) ? `${parent}${name}` : `${parent}${separator}${name}`
}

/** The folder that holds absolute `path`, null at the top. */
export function parentPath(path: string): string | null {
  return folderCrumbs(path).at(-2)?.path ?? null
}

/** The folder typed `path` names before its last separator, the top itself when that is
 * the only one, and what follows that separator. Null without a separator. */
export function splitTyped(path: string): { folder: string; partial: string } | null {
  const separator = separatorOf(path)
  const at = path.lastIndexOf(separator)
  if (at < 0) return null
  const head = path.slice(0, at + 1)
  const top = head === "/" || /^[A-Za-z]:\\$/.test(head)
  return { folder: top ? head : path.slice(0, at), partial: path.slice(at + 1) }
}

/** What Tab makes of typed `path` with `names` the folders inside `folder`, the folder
 * it names before its last separator: the one name its last part starts, with a
 * separator after it, and that folder to open, else as much more as every name it
 * starts shares, matching case first, then ignoring it. Null when that adds nothing. */
export function completePath(path: string, folder: string, names: readonly string[]): { path: string; opens: string | null } | null {
  const partial = splitTyped(path)?.partial
  if (partial === undefined) return null
  const exact = names.filter((name) => name.startsWith(partial))
  const lower = partial.toLowerCase()
  const matches = exact.length > 0 ? exact : names.filter((name) => name.toLowerCase().startsWith(lower))
  const [first, ...rest] = matches
  if (first === undefined) return null
  if (rest.length === 0) {
    const opens = childPath(folder, first)
    return { path: `${opens}${separatorOf(folder)}`, opens }
  }
  const fold = (text: string) => (exact.length > 0 ? text : text.toLowerCase())
  let shared = first.length
  for (const name of rest) {
    while (fold(name.slice(0, shared)) !== fold(first.slice(0, shared))) shared--
  }
  return shared > partial.length ? { path: childPath(folder, first.slice(0, shared)), opens: null } : null
}

/** Whether `path` is `root` or lies under it, both spelled with `/`. */
export function within(root: string, path: string): boolean {
  return path === root || path.startsWith(root.endsWith("/") ? root : `${root}/`)
}

/** Where `path` is once `from`, the entry it is or lies under, moved to `to`. */
export function movedPath(path: string, from: string, to: string): string {
  return within(from, path) ? `${to}${path.slice(from.length)}` : path
}

/** Whether `path` goes through a folder whose name starts with a dot. */
export function throughDotFolder(path: string): boolean {
  return path.split(/[\\/]/).some((name) => name.startsWith(".") && name !== "." && name !== "..")
}

/** Whether `path` starts at the top of a POSIX or a Windows file system. */
export function isAbsolute(path: string): boolean {
  return path.startsWith("/") || path.startsWith("\\\\") || /^[A-Za-z]:[\\/]/.test(path)
}

/** The absolute POSIX path `path` names, a relative one resolved against `cwd`, with `.` and `..`
 * folded. A relative path without `cwd`, and one that climbs above the top, name none. */
export function resolvePath(path: string, cwd: string | null): string | null {
  if (!path.startsWith("/") && !cwd) return null
  const parts: string[] = []
  for (const part of (path.startsWith("/") ? path : `${cwd}/${path}`).split("/")) {
    if (part === "..") {
      if (parts.pop() === undefined) return null
    } else if (part && part !== ".") parts.push(part)
  }
  return parts.length > 0 ? `/${parts.join("/")}` : null
}
