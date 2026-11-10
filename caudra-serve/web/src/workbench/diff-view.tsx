import { useEffect, useRef, useState } from "react"
import { NoncedFileDiff } from "@/lib/pierre-csp"

const MAX_DIFF_CHARACTERS = 1_000_000

export default function DiffView({ path, old, next, split = false, fit = false }: { path: string; old: string; next: string; split?: boolean; fit?: boolean }) {
  const host = useRef<HTMLDivElement>(null)
  const [error, setError] = useState<string | null>(null)
  const oversized = old.length + next.length > MAX_DIFF_CHARACTERS
  useEffect(() => {
    if (!host.current || oversized) return
    const diff = new NoncedFileDiff({ diffStyle: split ? "split" : "unified", theme: { dark: "github-dark", light: "github-light" }, themeType: document.documentElement.classList.contains("dark") ? "dark" : "light", disableFileHeader: true, overflow: "wrap", lineDiffType: "word", tokenizeMaxLineLength: 1000 })
    const observer = new MutationObserver(() => diff.setThemeType(document.documentElement.classList.contains("dark") ? "dark" : "light"))
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] })
    try {
      diff.render({ oldFile: { name: path, contents: old }, newFile: { name: path, contents: next }, containerWrapper: host.current })
      setError(null)
    } catch (error) { setError(error instanceof Error ? error.message : String(error)) }
    return () => { observer.disconnect(); diff.cleanUp() }
  }, [path, old, next, split, oversized])
  if (oversized) return <p className="wb-empty">This diff is too large to render here. Review it in your local Git client.</p>
  return <div className={fit ? "min-w-0" : "min-h-0 min-w-0 flex-1 overflow-auto overscroll-contain"} aria-label={`Diff for ${path}`}>
    {error && <p role="alert" className="wb-error">{error}</p>}
    <div ref={host} />
  </div>
}
