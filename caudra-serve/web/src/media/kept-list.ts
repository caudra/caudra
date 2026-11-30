/** Unsaved edits closed views let go of, oldest first, which a view subscribes to. */
export class KeptList<Entry> {
  private kept: readonly Entry[] = []
  private readonly listeners = new Set<() => void>()

  readonly subscribe = (listener: () => void) => {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  readonly all = (): readonly Entry[] => this.kept

  keep(kept: Entry) {
    this.set([...this.kept, kept])
  }

  drop(kept: Entry) {
    this.set(this.kept.filter((other) => other !== kept))
  }

  private set(kept: readonly Entry[]) {
    this.kept = kept
    for (const listener of this.listeners) listener()
  }
}
