type Plain = Record<string, unknown>

function isPlain(value: unknown): value is Plain {
  if (value === null || typeof value !== "object") return false
  const prototype = Object.getPrototypeOf(value)
  return prototype === Object.prototype || prototype === null
}

/** `next`, reusing every part of `previous` it equals, and `previous` itself when the two are
 * equal: a reply read again keeps the identity of what it did not change, so what renders it
 * from the store sees no change. Only plain objects and arrays are compared by value. */
export function shared<T>(previous: unknown, next: T): T {
  if (Object.is(previous, next)) return previous as T
  if (Array.isArray(previous) && Array.isArray(next)) {
    let same = previous.length === next.length
    const items = next.map((item, index) => {
      const kept = shared(previous[index], item)
      if (kept !== previous[index]) same = false
      return kept
    })
    return (same ? previous : items) as T
  }
  if (isPlain(previous) && isPlain(next)) {
    const previousKeys = Object.keys(previous)
    const nextKeys = Object.keys(next)
    let same = previousKeys.length === nextKeys.length
    const merged: Plain = {}
    for (const key of nextKeys) {
      const kept = shared(previous[key], next[key])
      if (kept !== previous[key] || !Object.hasOwn(previous, key)) same = false
      merged[key] = kept
    }
    return (same ? previous : merged) as T
  }
  return next
}

/** `next` as {@link shared} keeps it, matching each item to the previous one with the same
 * `key` rather than at the same index, so a row added at the top keeps the rest. */
export function sharedBy<T>(previous: readonly T[] | null | undefined, next: T[], key: (item: T) => string): T[] {
  if (!previous) return next
  const before = new Map(previous.map((item) => [key(item), item]))
  let same = previous.length === next.length
  const items = next.map((item, index) => {
    const kept = shared(before.get(key(item)), item)
    if (kept !== previous[index]) same = false
    return kept
  })
  return same ? (previous as T[]) : items
}
