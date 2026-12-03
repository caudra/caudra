import { CircleCheckIcon, CircleXIcon, LoaderCircleIcon } from "lucide-react"
import { cn } from "cn"

import { passedText, type TestState } from "@/models/form"

export const TESTING = "Testing…"

/** One line on how a test of an endpoint went: running, what the endpoint answered, or why it failed. */
export function TestLine({ test }: { test: TestState }) {
  const passed = test.state === "done" && test.tested.outcome === "passed"
  const Icon = test.state === "testing" ? LoaderCircleIcon : passed ? CircleCheckIcon : CircleXIcon
  const text =
    test.state === "testing" ? TESTING : test.state === "refused" ? test.message : test.tested.outcome === "passed" ? passedText(test.tested) : test.tested.reason
  return (
    <p
      role="status"
      className={cn("flex items-start gap-1.5 text-xs break-words", test.state === "testing" ? "text-muted-foreground" : passed ? "text-emerald-700 dark:text-emerald-400" : "text-destructive")}
      data-testid="model-test-result"
      data-outcome={test.state === "testing" ? "testing" : passed ? "passed" : "failed"}
    >
      <Icon aria-hidden className={cn("mt-px size-3.5 shrink-0", test.state === "testing" && "animate-spin motion-reduce:animate-none")} />
      <span className="min-w-0">{text}</span>
    </p>
  )
}
