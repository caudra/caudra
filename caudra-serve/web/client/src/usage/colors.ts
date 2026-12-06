const FNV_OFFSET = 0x811c9dc5
const FNV_PRIME = 0x01000193

function hash(key: string): number {
  let value = FNV_OFFSET
  for (let index = 0; index < key.length; index++) value = Math.imul(value ^ key.charCodeAt(index), FNV_PRIME)
  return value >>> 0
}

/** Each key's colour slot, from its own name rather than its rank, so a key keeps its colour when a filter or the range
 * reorders the keys. A key takes the slot its name picks unless a key ahead of it in name order picks that slot too;
 * those keys take the free slots left over. The same keys always get the same slots, whatever their order, and keys no
 * more than `slots` get one slot each. */
export function colorSlots(keys: Iterable<string>, slots: number): Map<string, number> {
  const ordered = [...new Set(keys)].map((key) => ({ key, hash: hash(key) })).sort((left, right) => left.hash - right.hash || (left.key < right.key ? -1 : 1))
  const assigned = new Map<string, number>()
  const taken = new Set<number>()
  const displaced: string[] = []
  for (const { key, hash } of ordered) {
    const slot = hash % slots
    if (taken.has(slot)) displaced.push(key)
    else {
      taken.add(slot)
      assigned.set(key, slot)
    }
  }
  let free = 0
  for (const key of displaced) {
    while (taken.size < slots && taken.has(free)) free++
    const slot = taken.size < slots ? free : hash(key) % slots
    taken.add(slot)
    assigned.set(key, slot)
  }
  return assigned
}
