/** `release`, run by the first call only, so a stop called twice counts once. */
export function once(release: () => void): () => void {
  let held = true
  return () => {
    if (!held) return
    held = false
    release()
  }
}
