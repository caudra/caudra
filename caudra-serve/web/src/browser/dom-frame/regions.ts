import { NodeType, type addedNodeMutation, type serializedNodeWithId } from "@rrweb/types"

const REGION_TAGS = new Set(["canvas", "iframe"])

/** Whether added nodes may hold a new region: a canvas, an iframe, or a shadow host, whose
 * contents only a full walk finds. Text and attribute churn never changes the regions, so the
 * copy skips that walk for it. */
export function addsRegions(adds: addedNodeMutation[]): boolean {
  const pending: serializedNodeWithId[] = adds.map((added) => added.node)
  for (let node = pending.pop(); node; node = pending.pop()) {
    if (node.isShadowHost) return true
    if (node.type === NodeType.Element && REGION_TAGS.has(node.tagName)) return true
    if ("childNodes" in node) for (const child of node.childNodes) pending.push(child)
  }
  return false
}
