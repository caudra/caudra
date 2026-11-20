import type { workbenchClient } from "@/workbench/client"
import type { CommitOrigin } from "@/workbench/schema"
import type { OriginTarget } from "#web/sessions/origin-chip"

/** `origin` on the machine `client` reads its repository from, or on the
 * hub itself when the hub named it: a terminal of the hub's machine serves
 * only the sessions it has open, and a session one holds opens there anyway. */
export function originTarget({ session, title, cwd }: CommitOrigin, { node, instance, originsFromHub }: Pick<ReturnType<typeof workbenchClient>, "node" | "instance" | "originsFromHub">): OriginTarget {
  const target = { id: session, title, cwd }
  if (originsFromHub) return target
  return { ...target, ...node ? { node } : {}, ...instance ? { instance } : {} }
}
