/** ConEmu's progress states: none, normal, error, indeterminate, paused. */
export type ProgressState = 1 | 2 | 3 | 4
export interface Progress {
  state: ProgressState
  /** 0 to 100; absent for an indeterminate state. */
  percent: number | null
}

/** Where the shell is by OSC 133: at its prompt or line editor, or running a command. */
export type PromptState = "input" | "command"
