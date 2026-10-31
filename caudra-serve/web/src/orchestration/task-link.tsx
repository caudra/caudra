import { useRouter } from "@tanstack/react-router"
import type { ReactNode } from "react"

export function TaskLink({
  taskId,
  sessionId,
  children = "Open in Tasks"
}: {
  taskId?: string
  sessionId?: string
  children?: ReactNode
}) {
  const router = useRouter({ warn: false })
  const search = { panel: "tasks" as const, ...(taskId ? { task: taskId } : {}) }
  const href = `${sessionId ? `/sessions/${encodeURIComponent(sessionId)}` : ""}?${new URLSearchParams(search)}`
  return (
    <a
      className="inline-flex min-h-11 min-w-0 items-center break-words text-xs underline decoration-muted-foreground/50 underline-offset-4 focus-visible:outline-2 focus-visible:outline-ring"
      href={href}
      onClick={(event) => {
        if (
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
