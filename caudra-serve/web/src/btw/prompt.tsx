import { ABOUT_FORM, aboutTask, askedFrom, NEW_THREAD } from "@/btw/words"
import type { AsidePrompt } from "@/chat/types"
import { COPY_SKIP } from "#web/chat/selection-markdown"

const FACT = "text-xs text-muted-foreground"
const SKIPPED = { [COPY_SKIP]: true }

/** The line that parts a side conversation from the one before it. */
export function ThreadBreak() {
  return (
    <p
      className="mb-3 flex items-center gap-2 text-xs text-muted-foreground before:h-px before:flex-1 before:bg-border after:h-px after:flex-1 after:bg-border"
      data-testid="btw-thread-break"
      {...SKIPPED}
    >
      {NEW_THREAD}
    </p>
  )
}

/** Who asked a side question, and what about, over its text. */
export function AsideFacts({ aside }: { aside: AsidePrompt }) {
  return <>
    {aside.from !== undefined && <p className={FACT} data-testid="btw-from" {...SKIPPED}>{askedFrom(aside.from)}</p>}
    {aside.clarifying && <p className={FACT} data-testid="btw-clarifying" {...SKIPPED}>{ABOUT_FORM}</p>}
    {aside.taskId !== undefined && <p className={FACT} data-testid="btw-task" {...SKIPPED}>{aboutTask(aside.taskId)}</p>}
  </>
}
