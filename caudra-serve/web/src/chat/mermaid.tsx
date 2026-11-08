import { useEffect, useId, useState } from "react"
import DOMPurify from "dompurify"
import { getNonce } from "get-nonce"
import frameUrl from "@/chat/mermaid-frame.ts?worker&url"

import { CodeBlock } from "@/chat/code-block"

const MAX_DIAGRAM_CHARS = 16 * 1024
const MAX_DIAGRAM_LINES = 200
const MAX_SVG_CHARS = 1024 * 1024
const RENDER_TIMEOUT_MS = 10000

export default function Diagram({ text }: { text: string }) {
  const id = useId().replace(/[^a-zA-Z0-9]/g, "")
  const [svg, setSvg] = useState<string | null>(null)
  const [css, setCss] = useState("")
  const [error, setError] = useState<string | null>(null)
  const [dark, setDark] = useState(() => document.documentElement.classList.contains("dark"))
  useEffect(() => {
    const observer = new MutationObserver(() =>
      setDark(document.documentElement.classList.contains("dark"))
    )
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] })
    return () => observer.disconnect()
  }, [])
  useEffect(() => {
    let current = true
    setSvg(null)
    setCss("")
    setError(null)
    if (
      text.length > MAX_DIAGRAM_CHARS ||
      text.split("\n").length > MAX_DIAGRAM_LINES ||
      text.includes("%%{") ||
      text.startsWith("---") ||
      /^\s*(?:classDef|style|click)\s/m.test(text)
    ) {
      setError("Large diagrams and custom diagram styles are shown as source.")
      return
    }
    const frame = document.createElement("iframe")
    frame.setAttribute("sandbox", "allow-scripts allow-same-origin")
    frame.setAttribute("aria-hidden", "true")
    frame.tabIndex = -1
    frame.style.cssText =
      "position:fixed;left:-10000px;top:0;width:1024px;height:768px;visibility:hidden;pointer-events:none"
    frame.srcdoc = `<!doctype html><html><body><script type="module" src="${frameUrl}"></script></body></html>`
    const timeout = setTimeout(() => {
      if (current) setError("The diagram could not be rendered. Its source is shown instead.")
      frame.remove()
    }, RENDER_TIMEOUT_MS)
    const receive = (event: MessageEvent) => {
      if (!current || event.source !== frame.contentWindow || event.origin !== location.origin)
        return
      if (event.data?.type === "diagram-ready") {
        frame.contentWindow?.postMessage(
          { type: "render-diagram", id: `diagram${id}`, text, dark, styleNonce: getNonce() ?? "" },
          location.origin
        )
        return
      }
      if (event.data?.type !== "diagram-rendered" || event.data.id !== `diagram${id}`) return
      clearTimeout(timeout)
      if (typeof event.data.svg !== "string" || event.data.svg.length > MAX_SVG_CHARS) {
        setError("The diagram could not be rendered. Its source is shown instead.")
        frame.remove()
        return
      }
      const unstyled = event.data.svg
        .replace(/\sstyle\s*=/gi, " data-diagram-style=")
        .replace(/<style\b[^>]*>[\s\S]*?<\/style>/gi, "")
      const clean = DOMPurify.sanitize(unstyled, {
        USE_PROFILES: { svg: true, svgFilters: true },
        FORBID_TAGS: ["foreignObject", "a", "image", "script", "style"],
        FORBID_ATTR: ["href", "xlink:href", "style", "data-diagram-style"]
      })
      if (current) setSvg(clean)
      if (
        typeof event.data.css === "string" &&
        event.data.css.length < MAX_SVG_CHARS &&
        !/url\s*\(|@import|@font-face/i.test(event.data.css)
      )
        setCss(event.data.css)
      frame.remove()
    }
    window.addEventListener("message", receive)
    document.body.append(frame)
    return () => {
      current = false
      clearTimeout(timeout)
      window.removeEventListener("message", receive)
      frame.remove()
    }
  }, [text, dark, id])
  return (
    <figure className="my-2 min-w-0 overflow-auto rounded-md border p-3" data-testid="mermaid">
      {css && <style nonce={getNonce()}>{css}</style>}
      {svg ? (
        <div role="img" aria-label="Diagram" dangerouslySetInnerHTML={{ __html: svg }} />
      ) : (
        <p className="text-xs text-muted-foreground">{error ?? "Rendering diagram…"}</p>
      )}
      <details>
        <summary className="cursor-pointer py-2 text-xs text-muted-foreground">
          Diagram source
        </summary>
        <CodeBlock text={text} language="mermaid" />
      </details>
    </figure>
  )
}
