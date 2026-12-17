import { useContext, useEffect, useId, useLayoutEffect, useRef, useState } from "react"
import DOMPurify from "dompurify"
import { detectType, load, render, type RenderOptions } from "pele/lazy"

import { CodeBlock } from "#web/chat/code-block"
import { FollowOutput } from "#web/chat/follow-output"

const MAX_DIAGRAM_CHARS = 16 * 1024
const MAX_EDGES = 500
const MAX_SVG_CHARS = 1024 * 1024
const TAG = /<[^<>]*>/g
const STYLE_ATTRIBUTE = /(\s)style="/g
const DEFERRED_STYLE = "data-pele-style"
const UNSAFE_STYLE = /url\(\s*(?!['"]?#)|@import|\\/i
const UNDRAWN = "The diagram could not be rendered. Its source is shown instead."

/** Pele's SVG, sanitized, with its inline styles set through the CSSOM,
 * which the page's style policy allows where a `style` attribute is
 * refused. A style that loads anything is dropped. */
export function diagramNode(svg: string): DocumentFragment {
  const deferred = svg.replace(TAG, (tag) => tag.replace(STYLE_ATTRIBUTE, `$1${DEFERRED_STYLE}="`))
  const fragment = DOMPurify.sanitize(deferred, {
    USE_PROFILES: { svg: true, svgFilters: true },
    FORBID_TAGS: ["foreignObject", "a", "image", "use", "script", "style"],
    FORBID_ATTR: ["href", "xlink:href", "style"],
    RETURN_DOM_FRAGMENT: true
  })
  for (const element of fragment.querySelectorAll<SVGElement>(`[${DEFERRED_STYLE}]`)) {
    const style = element.getAttribute(DEFERRED_STYLE) ?? ""
    element.removeAttribute(DEFERRED_STYLE)
    if (!UNSAFE_STYLE.test(style)) element.style.cssText = style
  }
  return fragment
}

function drawing(text: string, options: RenderOptions): DocumentFragment | null {
  try {
    return diagramNode(render(text, options).svg)
  } catch {
    return null
  }
}

export function settledLines(text: string): string {
  const lines = text.split("\n").slice(0, -1)
  return lines.length < 2 ? "" : lines.join("\n")
}

/** A Mermaid diagram drawn by Pele in the page, laid out for the width it
 * has, in the theme's colors. Source Pele cannot draw shows as code. */
export default function Diagram({ text, live = false }: { text: string; live?: boolean }) {
  const follow = useContext(FollowOutput)
  const prefix = useId().replace(/[^a-zA-Z0-9]/g, "")
  const figure = useRef<HTMLElement>(null)
  const host = useRef<HTMLDivElement>(null)
  const [width, setWidth] = useState(0)
  const [drawn, setDrawn] = useState<boolean | null>(null)
  const source = live ? settledLines(text) : text
  useLayoutEffect(follow, [follow, drawn, width])
  useEffect(() => {
    const observer = new ResizeObserver(([entry]) => setWidth(Math.round(entry!.contentRect.width)))
    observer.observe(figure.current!)
    return () => observer.disconnect()
  }, [])
  useEffect(() => {
    if (width === 0 || (live && source === "")) return
    let current = true
    void load(detectType(source))
      .catch(() => false)
      .then((loaded) => {
        if (!current) return
        const style = getComputedStyle(figure.current!)
        const node = loaded
          ? drawing(source, {
              idPrefix: `diagram${prefix}`,
              maxWidth: width,
              fontFamily: style.fontFamily,
              fontSize: parseFloat(style.fontSize),
              links: false,
              images: false,
              limit: MAX_DIAGRAM_CHARS,
              maxEdges: MAX_EDGES,
              outputLimit: MAX_SVG_CHARS
            })
          : null
        if (node) host.current!.replaceChildren(node)
        if (node || !live) setDrawn(node !== null)
      })
    return () => {
      current = false
    }
  }, [source, live, width, prefix])
  return (
    <figure ref={figure} className="my-2 min-w-0 overflow-auto rounded-md border p-3" data-testid="mermaid">
      <div ref={host} role="img" aria-label="Diagram" hidden={!drawn} />
      {live && !drawn ? (
        <CodeBlock text={text} language="mermaid" />
      ) : drawn === false ? (
        <>
          <p className="pb-2 text-xs text-muted-foreground">{UNDRAWN}</p>
          <CodeBlock text={text} language="mermaid" />
        </>
      ) : (
        <>
          {drawn === null && <p className="text-xs text-muted-foreground">Rendering diagram…</p>}
          <details>
            <summary className="py-2 text-xs text-muted-foreground">Diagram source</summary>
            <CodeBlock text={text} language="mermaid" />
          </details>
        </>
      )}
    </figure>
  )
}
