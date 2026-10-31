import { PencilIcon } from "lucide-react"
import { lazy, Suspense, useState } from "react"

import { Button } from "@/components/ui/button"

const RenameSession = lazy(() => import("@/sessions/rename-form"))

export function SessionTitle({
  id,
  title,
  cwd,
}: {
  id: string
  title: string | null
  cwd: string | null
}) {
  const [editing, setEditing] = useState(false)
  const name = title || "New session"
  return editing ? (
    <Suspense fallback={<p className="text-sm">{name}</p>}>
      <RenameSession
        session={{ id, cwd: cwd ?? "", title, name }}
        close={() => setEditing(false)}
      />
    </Suspense>
  ) : (
    <div className="flex min-w-0 items-center gap-1">
      <p className="truncate text-sm font-medium" data-testid="session-title">
        {name}
      </p>
      <Button
        variant="ghost"
        size="icon-sm"
        aria-label="Rename session"
        onClick={() => setEditing(true)}
      >
        <PencilIcon className="size-3" />
      </Button>
    </div>
  )
}
