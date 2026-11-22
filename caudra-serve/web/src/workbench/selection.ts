/** The rows picked in a list, and the row a Shift range starts from. */
export type Selection = { paths: ReadonlySet<string>; anchor: string | null }

/** How a pick changes the selection: `only` that row, `toggle` it, the `range` from the anchor, or `add` that range to what is picked. */
export type Pick = "only" | "toggle" | "range" | "add"

export const NO_SELECTION: Selection = { paths: new Set(), anchor: null }

/** The pick a click or an arrow key makes, from the modifier keys held: Ctrl on Linux and Windows, Command on macOS. */
export function pickOf(event: { shiftKey: boolean; ctrlKey: boolean; metaKey: boolean }): Pick {
  const toggling = event.ctrlKey || event.metaKey
  if (event.shiftKey) return toggling ? "add" : "range"
  return toggling ? "toggle" : "only"
}

/** The selection after picking `path` among `keys`, the rows in order. A range from an anchor no longer listed starts at `path`. */
export function pick(selection: Selection, keys: readonly string[], path: string, how: Pick): Selection {
  if (how === "only") return selection.anchor === path && selection.paths.size === 1 && selection.paths.has(path) ? selection : { paths: new Set([path]), anchor: path }
  if (how === "toggle") {
    const paths = new Set(selection.paths)
    if (!paths.delete(path)) paths.add(path)
    return { paths, anchor: path }
  }
  const to = keys.indexOf(path)
  const from = selection.anchor === null ? -1 : keys.indexOf(selection.anchor)
  if (to < 0) return selection
  const start = from < 0 ? to : from
  const range = keys.slice(Math.min(start, to), Math.max(start, to) + 1)
  return { paths: new Set(how === "add" ? [...selection.paths, ...range] : range), anchor: from < 0 ? path : selection.anchor }
}
