import type { ShellState } from "@/store"

type Seen = Pick<ShellState, "connection" | "info">

const UNKNOWN_VERSION = "Server version unknown"

/** Whether the page shows what the server gave it: while the server answers,
 * and while one that answered before is unreachable, so open tabs keep their
 * place until it is back. */
export function isSignedIn({ connection, info }: Seen): boolean {
  return connection === "online" || (connection === "unreachable" && info !== null)
}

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
