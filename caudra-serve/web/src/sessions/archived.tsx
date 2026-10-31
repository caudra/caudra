import { useEffect } from "react"

import { SidebarMenu } from "@/components/ui/sidebar"
import { Note } from "@/sessions/session-list"
import { SessionRow } from "@/sessions/session-row"
import { useApp } from "@/store"

export default function ArchivedSessions() {
  const rows = useApp((state) => state.archived)
  const loading = useApp((state) => state.archiveLoading)
  const error = useApp((state) => state.archiveError)
  const more = useApp((state) => state.archivedCursor !== null)
  const show = useApp((state) => state.showArchived)
  useEffect(() => {
    if (rows === null && !loading && !error) void show()
  }, [rows, loading, error, show])
  if (error)
    return (
      <>
        <Note text={error} />
        <button className="min-h-11 px-2 text-xs underline" onClick={() => void show()}>
          Retry archived sessions
        </button>
      </>
    )
  return (
    <>
      {rows?.length === 0 && <Note text="No archived sessions." />}
      <SidebarMenu>
        {rows?.map((row) => (
          <SessionRow key={row.id} session={row} showProject />
        ))}
      </SidebarMenu>
      {loading && <Note text="Loading archived sessions…" />}
      {more && (
        <button
          className="min-h-11 px-2 text-xs underline"
          disabled={loading}
          onClick={() => void show(true)}
        >
          Show more archived sessions
        </button>
      )}
    </>
  )
}
