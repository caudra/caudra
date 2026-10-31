import { useEffect, useRef, useState } from "react"
import { DiffHunksRenderer, FileDiff, type FileDiffOptions } from "@pierre/diffs"
import { getOrCreateWorkerPoolSingleton, type WorkerPoolManager } from "@pierre/diffs/worker"
import workerUrl from "@pierre/diffs/worker/worker-portable.js?url"
import { getNonce } from "get-nonce"

const CACHE_SIZE = 40
const MAX_DIFF_CHARACTERS = 1_000_000
const STYLE_ATTRIBUTE = "data-workbench-style"

function deferInlineStyles(nodes: Parameters<DiffHunksRenderer["renderPartialHTML"]>[0]) {
  for (const node of nodes) {
    if (node.type !== "element") continue
    if (typeof node.properties.style === "string") {
      node.properties[STYLE_ATTRIBUTE] = node.properties.style
      delete node.properties.style
    }
    deferInlineStyles(node.children)
  }
}

class NoncedHunksRenderer extends DiffHunksRenderer {
  override renderDiff(...args: Parameters<DiffHunksRenderer["renderDiff"]>) {
    const result = super.renderDiff(...args)
    if (result) {
      for (const nodes of [result.unifiedGutterAST, result.unifiedContentAST, result.deletionsGutterAST, result.deletionsContentAST, result.additionsGutterAST, result.additionsContentAST]) {
        if (nodes) deferInlineStyles(nodes)
      }
    }
    return result
  }
  override renderPartialHTML(...args: Parameters<DiffHunksRenderer["renderPartialHTML"]>) {
    deferInlineStyles(args[0])
    return super.renderPartialHTML(...args)
  }
}

class NoncedFileDiff extends FileDiff {
  constructor(options: FileDiffOptions<undefined, undefined>, pool: WorkerPoolManager) {
    super(options, pool)
    // Pierre's dynamic theme style must carry the server's CSP nonce before insertion.
    this.themeCSSStyle = document.createElement("style")
    this.themeCSSStyle.nonce = getNonce() ?? ""
  }
  protected override createHunksRenderer(options: FileDiffOptions<undefined, undefined>) {
    return new NoncedHunksRenderer(this.getHunksRendererOptions(options), this.getAnnotationSlotName, this.handleHighlightRender, this.workerManager)
  }
}

export default function DiffView({ path, old, next, split = false }: { path: string; old: string; next: string; split?: boolean }) {
  const host = useRef<HTMLDivElement>(null)
  const [error, setError] = useState<string | null>(null)
  const oversized = old.length + next.length > MAX_DIFF_CHARACTERS
  useEffect(() => {
    if (!host.current || oversized) return
    const pool = getOrCreateWorkerPoolSingleton({ poolOptions: { workerFactory: () => new Worker(workerUrl, { type: "module" }), poolSize: 2, totalASTLRUCacheSize: CACHE_SIZE }, highlighterOptions: { preferredHighlighter: "shiki-js", theme: { dark: "github-dark", light: "github-light" } } })
    const diff = new NoncedFileDiff({ diffStyle: split ? "split" : "unified", theme: { dark: "github-dark", light: "github-light" }, themeType: document.documentElement.classList.contains("dark") ? "dark" : "light", disableFileHeader: true, overflow: "wrap", lineDiffType: "word", tokenizeMaxLineLength: 1000, useCSSClasses: true,
      onPostRender: container => {
        // CSP permits trusted DOM style assignments, not styles parsed from Pierre's HTML.
        for (const element of container.shadowRoot?.querySelectorAll<HTMLElement>(`[${STYLE_ATTRIBUTE}]`) ?? []) {
          element.style.cssText = element.getAttribute(STYLE_ATTRIBUTE) ?? ""
          element.removeAttribute(STYLE_ATTRIBUTE)
        }
      },
    }, pool)
    const observer = new MutationObserver(() => diff.setThemeType(document.documentElement.classList.contains("dark") ? "dark" : "light"))
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] })
    try {
      diff.render({ oldFile: { name: path, contents: old }, newFile: { name: path, contents: next }, containerWrapper: host.current })
      setError(null)
    } catch (error) { setError(error instanceof Error ? error.message : String(error)) }
    return () => { observer.disconnect(); diff.cleanUp() }
  }, [path, old, next, split, oversized])
  if (oversized) return <p className="wb-empty">This diff is too large to render here. Review it in your local Git client.</p>
  return <div className="min-h-0 min-w-0 flex-1 overflow-auto overscroll-contain" aria-label={`Diff for ${path}`}>
    {error && <p role="alert" className="wb-error">{error}</p>}
    <div ref={host} />
  </div>
}
