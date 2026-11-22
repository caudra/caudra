export type PillTone = "muted" | "busy" | "ok" | "warn" | "error"

const STATE_TONES: Record<string, PillTone> = {
  running: "busy",
  active: "busy",
  cancelling: "busy",
  working: "busy",
  starting: "busy",
  queued: "busy",
  pending: "busy",
  completed: "ok",
  complete: "ok",
  done: "ok",
  succeeded: "ok",
  paused: "warn",
  waiting: "warn",
  blocked: "warn",
  held: "warn",
  interrupted: "warn",
  failed: "error",
  error: "error",
}

export function stateTone(state: string): PillTone {
  const key = state.toLowerCase()
  return Object.hasOwn(STATE_TONES, key) ? STATE_TONES[key] : "muted"
}
