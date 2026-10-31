import { SaxesParser } from "saxes"

const SVG_NAMESPACE = "http://www.w3.org/2000/svg"
const XLINK_NAMESPACE = "http://www.w3.org/1999/xlink"
const MAX_ELEMENTS = 30_000
const MAX_DEPTH = 256
const TAGS = new Set(
  "svg g defs symbol use title desc path rect circle ellipse line polyline polygon text tspan textPath clipPath mask pattern linearGradient radialGradient stop filter feBlend feColorMatrix feComponentTransfer feComposite feConvolveMatrix feDiffuseLighting feDisplacementMap feDistantLight feDropShadow feFlood feFuncA feFuncB feFuncG feFuncR feGaussianBlur feMerge feMergeNode feMorphology feOffset fePointLight feSpecularLighting feSpotLight feTile feTurbulence".split(
    " "
  )
)
const ATTRIBUTES = new Set(
  "id class viewBox preserveAspectRatio x y x1 x2 y1 y2 cx cy r rx ry width height d points pathLength transform transform-origin fill fill-opacity fill-rule stroke stroke-width stroke-opacity stroke-dasharray stroke-dashoffset stroke-linecap stroke-linejoin stroke-miterlimit opacity color color-interpolation color-interpolation-filters display visibility font-family font-size font-style font-weight text-anchor dominant-baseline alignment-baseline letter-spacing word-spacing textLength lengthAdjust dx dy rotate startOffset gradientUnits gradientTransform spreadMethod offset stop-color stop-opacity clip-path clip-rule clipPathUnits mask maskUnits maskContentUnits patternUnits patternContentUnits patternTransform filter filterUnits primitiveUnits in in2 result mode type values operator k1 k2 k3 k4 stdDeviation flood-color flood-opacity lighting-color surfaceScale diffuseConstant specularConstant specularExponent limitingConeAngle azimuth elevation scale xChannelSelector yChannelSelector baseFrequency numOctaves seed stitchTiles radius order kernelMatrix divisor bias targetX targetY edgeMode preserveAlpha amplitude exponent intercept slope tableValues".split(
    " "
  )
)
const LOCAL_REFERENCE = /^#[\w:.-]+$/
const LOCAL_PAINT = /^url\(\s*["']?#[\w:.-]+["']?\s*\)$/i
const escape = (value: string) =>
  value
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")

export function inertSvg(text: string): string {
  const parser = new SaxesParser({ xmlns: true })
  const output: string[] = []
  const included: boolean[] = []
  let elements = 0
  parser.on("doctype", () => {
    throw new Error("SVG document types are not supported. Download to view the original.")
  })
  parser.on("opentag", (tag) => {
    if (++elements > MAX_ELEMENTS || included.length >= MAX_DEPTH)
      throw new Error("This SVG exceeds the preview complexity limit.")
    if (included.length === 0 && tag.local !== "svg")
      throw new Error("This file does not contain an SVG image.")
    const keep =
      included.at(-1) !== false && TAGS.has(tag.local) && (!tag.uri || tag.uri === SVG_NAMESPACE)
    included.push(keep)
    if (!keep) return
    output.push(`<${tag.local}`)
    for (const attr of Object.values(tag.attributes)) {
      const value = attr.value.trim()
      if (attr.local === "href" && (!attr.uri || attr.uri === XLINK_NAMESPACE)) {
        if (LOCAL_REFERENCE.test(value)) output.push(` href="${escape(value)}"`)
      } else if (
        !attr.uri &&
        ATTRIBUTES.has(attr.local) &&
        (!/url\s*\(|[\\@]/i.test(value) || LOCAL_PAINT.test(value))
      ) {
        output.push(` ${attr.local}="${escape(value)}"`)
      }
    }
    output.push(">")
  })
  parser.on("closetag", (tag) => {
    if (included.pop()) output.push(`</${tag.local}>`)
  })
  const characters = (value: string) => {
    if (included.at(-1)) output.push(escape(value))
  }
  parser.on("text", characters)
  parser.on("cdata", characters)
  parser.write(text).close()
  if (!output.length) throw new Error("This file does not contain an SVG image.")
  return output.join("")
}
