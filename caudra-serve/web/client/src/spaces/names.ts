import { GENERAL, type SpaceId } from "@/spaces/api"

const SCOPED = /^(spc_\w+)\/(.*)$/

interface Memberships {
  topics?: string[]
  groups?: string[]
}

/** What tells the topic or consumer group `name` of `space` from one of another space, as the hub does. One of General
 * keeps its bare name. */
export const scopedName = (space: SpaceId, name: string) => (space === GENERAL ? name : `${space}/${name}`)

/** The space and the bare name in a {@link scopedName}. */
export function splitName(scoped: string): { space: SpaceId; name: string } {
  const [, space = GENERAL, name = scoped] = SCOPED.exec(scoped) ?? []
  return { space, name }
}

function renamed<T extends Memberships>(memberships: T, rename: (name: string) => string): T {
  const { topics, groups } = memberships
  return { ...memberships, ...(topics && { topics: topics.map(rename) }), ...(groups && { groups: groups.map(rename) }) }
}

/** The memberships of an agent or session of `space`, which the hub lists by bare names, by {@link scopedName}. */
export const scopedMemberships = <T extends Memberships>(memberships: T, space: SpaceId): T => renamed(memberships, (name) => scopedName(space, name))

/** `memberships` as the hub takes them back. */
export const bareMemberships = <T extends Memberships>(memberships: T): T => renamed(memberships, (scoped) => splitName(scoped).name)
