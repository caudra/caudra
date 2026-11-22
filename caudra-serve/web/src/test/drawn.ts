type Fiber = { child: Fiber | null; sibling: Fiber | null; type: unknown; memoizedState: unknown }

/** The hooks the first component `type` under `container` drew with last: a
 * component that draws again holds new ones, one that bails out the same. */
export function drawnWith(container: Element, type: unknown): unknown {
  const key = Object.keys(container).find((name) => name.startsWith("__reactContainer$"))!
  const find = (fiber: Fiber | null): Fiber | null => {
    for (let at = fiber; at; at = at.sibling) {
      if (at.type === type) return at
      const found = find(at.child)
      if (found) return found
    }
    return null
  }
  return find((container as unknown as Record<string, { stateNode: { current: Fiber } }>)[key]!.stateNode.current)!.memoizedState
}
