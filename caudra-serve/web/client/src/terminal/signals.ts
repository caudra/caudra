/** ConEmu's progress states: none, normal, error, indeterminate, paused. */
export type ProgressState = 1 | 2 | 3 | 4
export interface Progress {
  state: ProgressState
  /** 0 to 100; absent for an indeterminate state. */
  percent: number | null
}

export const PROGRESS_FAILED = 2
export const PROGRESS_PAUSED = 4
const PROGRESS_WORKING = "Working"

/** What a terminal's progress reads as: its percent, or Working while it names none. */
export function progressLabel(progress: Progress): string {
  return progress.percent === null ? PROGRESS_WORKING : `${progress.percent}%`
}

/** Where the shell is by OSC 133: at its prompt or line editor, or running a command. */
export type PromptState = "input" | "command"
