import type { NodeId } from "@/lib/node"

const SEPARATOR = "\n"

/** A computer or template on a machine, as many machines' lists choose it. */
export interface Chosen {
  node: NodeId
  id: string
}

/** What the lists of every machine have chosen, keyed by `chosenKey`, and the row a Shift range starts from. */
export interface MachineSelection {
  keys: ReadonlySet<string>
  anchor: string | null
}

export const NO_SELECTION: MachineSelection = { keys: new Set(), anchor: null }

export function chosenKey({ node, id }: Chosen): string {
  return `${node}${SEPARATOR}${id}`
}

export function chosenOf(key: string): Chosen {
  const at = key.indexOf(SEPARATOR)
  return { node: key.slice(0, at) as NodeId, id: key.slice(at + SEPARATOR.length) }
}

/** Chooses `key` or leaves it, which the next range starts from. */
export function toggle(selection: MachineSelection, key: string): MachineSelection {
  const keys = new Set(selection.keys)
  if (!keys.delete(key)) keys.add(key)
  return { keys, anchor: key }
}

/** Adds the rows of `section`, one machine's list in order, from the anchor to `key`. An anchor in another section, or
 * none, makes it a toggle. */
export function range(selection: MachineSelection, section: readonly string[], key: string): MachineSelection {
  const to = section.indexOf(key)
  const from = selection.anchor === null ? -1 : section.indexOf(selection.anchor)
  if (to < 0 || from < 0) return toggle(selection, key)
  const rows = section.slice(Math.min(from, to), Math.max(from, to) + 1)
  return { keys: new Set([...selection.keys, ...rows]), anchor: selection.anchor }
}

/** Chooses every row of `section`, or with `on` false leaves them all, keeping what other machines' lists chose. */
export function chooseAll(selection: MachineSelection, section: readonly string[], on: boolean): MachineSelection {
  const keys = new Set(selection.keys)
  for (const key of section) {
    if (on) keys.add(key)
    else keys.delete(key)
  }
  return { keys, anchor: selection.anchor }
}

/** Drops what no list shows any more, answering `selection` itself when nothing went. */
export function prune(selection: MachineSelection, shown: ReadonlySet<string>): MachineSelection {
  if ([...selection.keys].every((key) => shown.has(key))) return selection
  const keys = new Set([...selection.keys].filter((key) => shown.has(key)))
  return { keys, anchor: selection.anchor !== null && shown.has(selection.anchor) ? selection.anchor : null }
}

function counted(count: number, noun: string): string {
  return `${count} ${noun}${count === 1 ? "" : "s"}`
}

/** How many things are chosen, and on how many machines once more than one, such as "3 computers on 2 machines". */
export function selectionSummary(chosen: readonly Pick<Chosen, "node">[], noun: "computer" | "template"): string {
  const machines = new Set(chosen.map((item) => item.node)).size
  return machines > 1 ? `${counted(chosen.length, noun)} on ${machines} machines` : `${chosen.length} selected`
}
