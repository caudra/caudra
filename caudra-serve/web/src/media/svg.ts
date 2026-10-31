import DOMPurify from "dompurify"
import { inertSvg } from "./svg-markup"

export function svgDocument(text: string, nonce: string, zoom: number): string {
  const clean = DOMPurify.sanitize(inertSvg(text), {
    USE_PROFILES: { svg: true, svgFilters: true },
    FORBID_TAGS: [
      "style",
      "image",
      "feImage",
      "foreignObject",
      "a",
      "animate",
      "animateMotion",
      "animateTransform",
      "set"
    ],
    FORBID_ATTR: ["style", "xml:base"],
    RETURN_DOM_FRAGMENT: true
  })
  const svg = clean.querySelector("svg")
  if (!svg) throw new Error("This file does not contain an SVG image.")
  const page = document.implementation.createHTMLDocument("")
  const policy = page.createElement("meta")
  policy.httpEquiv = "Content-Security-Policy"
  policy.content = `default-src 'none'; style-src 'nonce-${nonce}'; base-uri 'none'; form-action 'none'`
  const style = page.createElement("style")
  style.setAttribute("nonce", nonce)
  style.textContent = `html,body{margin:0;width:100%;height:100%;overflow:hidden}body{display:grid;place-items:center}svg{width:${zoom * 100}%;height:${zoom * 100}%;max-width:none;max-height:none}`
  page.head.append(policy, style)
  page.body.append(svg)
  return `<!doctype html>${page.documentElement.outerHTML}`
}
