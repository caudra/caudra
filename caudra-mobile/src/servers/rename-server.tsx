import type { ServerRecord } from "~/servers/registry"
import { serverName } from "~/servers/server-name"
import { NameSheet } from "~/ui/name-sheet"

export const RENAME_SERVER = "Rename server"
export const RENAME_ACTION = "Rename…"
export const SERVER_NAME_LABEL = "Server name"
export const ON_THIS_PHONE = "Only this phone uses this name."
export const USE_SERVERS_NAME = "Use the server's name"

/** Names `server` on this phone, or with `null` goes back to the name the server gives itself. */
export function RenameServer({ server, onRename, onClose }: { server: ServerRecord; onRename: (label: string | null) => void; onClose: () => void }) {
  return (
    <NameSheet
      testID={`rename-server-${server.id}`}
      ids="server-name"
      title={RENAME_SERVER}
      detail={ON_THIS_PHONE}
      field={SERVER_NAME_LABEL}
      initial={serverName(server)}
      onSave={onRename}
      reset={server.label === undefined ? undefined : { label: USE_SERVERS_NAME, onReset: () => onRename(null) }}
      onClose={onClose}
    />
  )
}
