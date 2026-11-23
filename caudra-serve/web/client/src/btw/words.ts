export const SIDE_QUESTION = "Side question"
export const SIDE_DESCRIPTION = "Answered beside the conversation, with read-only tools. It never adds to the conversation."
export const SIDE_PLACEHOLDER = "Ask about this conversation"
export const NEW_THREAD = "New thread"
export const ANSWERING = "Answering…"
export const ASK = "Ask"
export const SIDE_THREAD = "Side questions"
export const ABOUT_FORM = "About the open question form"

export function askedFrom(from: string): string {
  return `Asked from ${from}`
}

export function aboutTask(taskId: string): string {
  return `About task ${taskId}`
}
