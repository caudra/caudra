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

/** Whether `path` is `root` or lies under it, both spelled with `/`. */
export function within(root: string, path: string): boolean {
  return path === root || path.startsWith(root.endsWith("/") ? root : `${root}/`)
}

/** Whether `path` goes through a folder whose name starts with a dot. */
export function throughDotFolder(path: string): boolean {
  return path.split(/[\\/]/).some((name) => name.startsWith(".") && name !== "." && name !== "..")
}

/** Whether `path` starts at the top of a POSIX or a Windows file system. */
export function isAbsolute(path: string): boolean {
  return path.startsWith("/") || /^[A-Za-z]:\\/.test(path)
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
