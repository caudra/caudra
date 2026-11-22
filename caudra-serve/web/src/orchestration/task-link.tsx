import { useRouter } from "@tanstack/react-router"
import { cn } from "cn"
import type { ComponentProps, ReactNode } from "react"

export const OPEN_IN_TASKS = "Open in Tasks"

export function TaskLink({
  taskId,
  sessionId,
  className,
  children = OPEN_IN_TASKS,
  ...props
}: {
  taskId?: string
  sessionId?: string
  className?: string
  children?: ReactNode
} & Omit<ComponentProps<"a">, "children">) {
  const router = useRouter({ warn: false })
  const search = { panel: "tasks" as const, ...(taskId ? { task: taskId } : {}) }
  const href = `${sessionId ? `/sessions/${encodeURIComponent(sessionId)}` : ""}?${new URLSearchParams(search)}`
  return (
    <a
      {...props}
      className={cn(
        "inline-flex min-h-11 min-w-0 items-center break-words text-xs underline decoration-muted-foreground/50 underline-offset-4 focus-visible:outline-2 focus-visible:outline-ring",
        className
      )}
      href={href}
      onClick={(event) => {
        props.onClick?.(event)
        if (
          event.defaultPrevented ||
          !router ||
          event.ctrlKey ||
          event.metaKey ||
          event.shiftKey ||
          event.altKey ||
          event.button !== 0
        )
          return
        event.preventDefault()
        if (sessionId)
          void router.navigate({ to: "/sessions/$sessionId", params: { sessionId }, search })
        else void router.navigate({ to: ".", search })
      }}
    >
      {children}
    </a>
  )
}
