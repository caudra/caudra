import { DiffHunksRenderer, FileDiff, type FileDiffOptions } from "@pierre/diffs"
import { getOrCreateWorkerPoolSingleton } from "@pierre/diffs/worker"
import DiffWorker from "@pierre/diffs/worker/worker-portable.js?worker"
import { getNonce } from "get-nonce"

const STYLE_ATTRIBUTE = "data-caudra-style"
const CACHE_SIZE = 50

function deferStyles(nodes: Parameters<DiffHunksRenderer["renderPartialHTML"]>[0]) {
  for (const node of nodes) {
    if (node.type !== "element") continue
    if (typeof node.properties.style === "string") {
      node.properties[STYLE_ATTRIBUTE] = node.properties.style
      delete node.properties.style
    }
    deferStyles(node.children)
  }
}

class NoncedHunks extends DiffHunksRenderer {
  override renderDiff(...args: Parameters<DiffHunksRenderer["renderDiff"]>) {
    const result = super.renderDiff(...args)
    if (result)
      for (const nodes of [
        result.unifiedGutterAST,
        result.unifiedContentAST,
        result.deletionsGutterAST,
        result.deletionsContentAST,
        result.additionsGutterAST,
        result.additionsContentAST
      ])
        if (nodes) deferStyles(nodes)
    return result
  }
  override renderPartialHTML(...args: Parameters<DiffHunksRenderer["renderPartialHTML"]>) {
    deferStyles(args[0])
    return super.renderPartialHTML(...args)
  }
}

export class NoncedFileDiff extends FileDiff {
  constructor(options: FileDiffOptions<undefined, undefined>) {
    const pool = getOrCreateWorkerPoolSingleton({
      poolOptions: {
        workerFactory: () => new DiffWorker(),
        poolSize: 2,
        totalASTLRUCacheSize: CACHE_SIZE
      },
      highlighterOptions: {
        preferredHighlighter: "shiki-js",
        theme: { dark: "github-dark", light: "github-light" }
      }
    })
    super(
      {
        ...options,
        useCSSClasses: true,
        onPostRender: (container) => {
          for (const element of container.shadowRoot?.querySelectorAll<HTMLElement>(
            `[${STYLE_ATTRIBUTE}]`
          ) ?? []) {
            element.style.cssText = element.getAttribute(STYLE_ATTRIBUTE) ?? ""
            element.removeAttribute(STYLE_ATTRIBUTE)
          }
        }
      },
      pool
    )
    this.themeCSSStyle = document.createElement("style")
    this.themeCSSStyle.nonce = getNonce() ?? ""
  }
  protected override createHunksRenderer(options: FileDiffOptions<undefined, undefined>) {
    return new NoncedHunks(
      this.getHunksRendererOptions(options),
      this.getAnnotationSlotName,
      this.handleHighlightRender,
      this.workerManager
    )
  }
}
