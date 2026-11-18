import type { BinarySideName, BinarySource } from "#web/binary/source"
import type { RevisionSource } from "@/media/model"
import type { workbenchClient } from "@/workbench/client"
import type { BinarySides, DiffQuery } from "@/workbench/schema"

/** The sides of the worktree diff `query` names, read through `client`'s `git/blob`. */
export function workbenchBinarySource(client: ReturnType<typeof workbenchClient>, query: DiffQuery, sides: BinarySides): BinarySource {
  return {
    path: query.path,
    firstDifference: sides.first_difference,
    side: side => sides[side],
    async url(side, signal) {
      return URL.createObjectURL(await (await client.blob(query, side, { signal })).blob())
    },
    async read(side, offset, length, signal) {
      const response = await client.blob(query, side, { range: `bytes=${offset}-${offset + length - 1}`, signal })
      return new Uint8Array(await response.arrayBuffer())
    },
    media: (side: BinarySideName): RevisionSource => ({
      type: "revision", worktreeId: client.worktreeId, side, node: client.node, instance: client.instance,
      path: query.path, from: query.from, target: query.target ?? "working",
      revision: "revision" in query ? query.revision : undefined, base: "base" in query ? query.base : undefined,
    }),
  }
}
