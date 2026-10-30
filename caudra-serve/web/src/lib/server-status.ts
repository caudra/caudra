import type { ShellState } from "@/store"

type Seen = Pick<ShellState, "connection" | "info">

const UNKNOWN_VERSION = "Server version unknown"

/** Only a server answering now is running; one gone quiet was last seen. */
export function serverSummary({ connection, info }: Seen): string | null {
  if (info === null) {
    return null
  }
  return connection === "online"
    ? `Caudra ${info.version} is running as process ${info.pid}.`
    : `Last seen: Caudra ${info.version}, process ${info.pid}.`
}

export function serverVersion({ connection, info }: Seen): string {
  if (info === null) {
    return UNKNOWN_VERSION
  }
  return connection === "online"
    ? `Server ${info.version}`
    : `Last seen: server ${info.version}`
}
