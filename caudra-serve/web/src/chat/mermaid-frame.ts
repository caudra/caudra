import mermaid from "mermaid"
import DOMPurify, { type Config } from "dompurify"

if (window === parent) throw new Error("The diagram renderer must run in its own frame.")

const createElement = document.createElement.bind(document)
const MAX_TEXT_CHARS = 16384
const MAX_EDGES = 100
const setAttribute = Element.prototype.setAttribute
const sanitize = DOMPurify.sanitize.bind(DOMPurify)
DOMPurify.sanitize = ((dirty: string | Node, config?: Config) =>
  sanitize(
    typeof dirty === "string"
      ? dirty
          .replace(/\sstyle\s*=/gi, " data-diagram-style=")
          .replace(/<style\b[^>]*>[\s\S]*?<\/style>/gi, "")
      : dirty,
    config
  )) as typeof DOMPurify.sanitize
Element.prototype.setAttribute = function (name: string, value: string) {
  if (name.toLowerCase() === "style" && (this instanceof HTMLElement || this instanceof SVGElement))
    this.style.cssText = value
  else setAttribute.call(this, name, value)
}

window.addEventListener("message", async (event: MessageEvent) => {
  if (
    event.source !== parent ||
    event.origin !== window.origin ||
    event.data?.type !== "render-diagram"
  )
    return
  const { text, id, dark, styleNonce } = event.data
  if (
    typeof text !== "string" ||
    typeof id !== "string" ||
    typeof styleNonce !== "string" ||
    !/^[a-zA-Z0-9]+$/.test(id) ||
    text.length > MAX_TEXT_CHARS ||
    text.includes("%%{") ||
    text.startsWith("---")
  )
    return
  try {
    const styles: HTMLElement[] = []
    document.createElement = ((name: string, options?: ElementCreationOptions) => {
      const element = createElement(name, options)
      if (name.toLowerCase() === "style") {
        element.setAttribute("nonce", styleNonce)
        styles.push(element)
      }
      return element
    }) as typeof document.createElement
    mermaid.initialize({
      startOnLoad: false,
      securityLevel: "strict",
      theme: dark ? "dark" : "default",
      maxTextSize: MAX_TEXT_CHARS,
      maxEdges: MAX_EDGES,
      flowchart: { htmlLabels: false },
      suppressErrorRendering: true
    })
    const result = await mermaid.render(id, text)
    parent.postMessage(
      {
        type: "diagram-rendered",
        id,
        svg: result.svg,
        css: styles.map((style) => style.textContent ?? "").join("\n")
      },
      window.origin
    )
  } catch {
    parent.postMessage({ type: "diagram-rendered", id, error: true }, window.origin)
  }
})
parent.postMessage({ type: "diagram-ready" }, window.origin)
