/**
 * Saves changed items behind the changes. A flush writes every item changed since the last one,
 * after any flush still writing, and keeps an item whose write failed for the next flush.
 */
export function createWriteBehind(write: (id: string) => Promise<void>, warn: (id: string, error: unknown) => void) {
  const changed = new Set<string>()
  let writing = Promise.resolve()

  async function writeChanged() {
    const ids = [...changed]
    changed.clear()
    await Promise.all(
      ids.map(async (id) => {
        try {
          await write(id)
        } catch (error) {
          changed.add(id)
          warn(id, error)
        }
      })
    )
  }

  return {
    change: (id: string) => void changed.add(id),
    forget: (id: string) => void changed.delete(id),
    flush: () => (writing = writing.then(writeChanged)),
  }
}
