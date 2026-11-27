const LINE_BREAK = /[\r\n]/
export const ENTER = "\r"

/** What reaches the terminal: a paste, bracketed when the program asked for it, or text typed as the keyboard types. */
export type ComposedStep = { paste: string } | { type: string }

/**
 * What the compose field hands the terminal for `text`, followed by Enter when `enter`. More than one line goes as one
 * paste, so a shell or an agent's prompt takes it whole instead of running each line. Empty text with Enter is Enter.
 */
export function composedSteps(text: string, enter: boolean): ComposedStep[] {
  const steps: ComposedStep[] = text === "" ? [] : [LINE_BREAK.test(text) ? { paste: text } : { type: text }]
  return enter ? [...steps, { type: ENTER }] : steps
}
