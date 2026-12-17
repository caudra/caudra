const fs = require("node:fs")
const path = require("node:path")

const WEB_CSS = path.resolve(__dirname, "../caudra-serve/web/src/theme.css")
const OUTPUT = path.resolve(__dirname, "src/theme/web-tokens.css")
const TOP_LEVEL_BLOCK = /^(@theme inline|:root|\.dark)\s*\{([^{}]*)\}/gm
const DECLARATION = /(--[\w-]+)\s*:\s*([^;]+);/g

function declarations(body) {
  return new Map([...body.matchAll(DECLARATION)].map(([, name, value]) => [name, value.trim()]))
}

function block(selector, variables) {
  const lines = [...variables].map(([name, value]) => `      ${name}: ${value};`)
  return `    ${selector} {\n${lines.join("\n")}\n    }`
}

/**
 * Uniwind reads themes from `@variant light` and `@variant dark`, each with the same variables. The web
 * keeps its tokens in `:root` and `.dark`, so translate them: dark inherits every light variable it does not set.
 */
function writeWebTheme() {
  const css = fs.readFileSync(WEB_CSS, "utf8")
  const blocks = { "@theme inline": new Map(), ":root": new Map(), ".dark": new Map() }
  for (const [, selector, body] of css.matchAll(TOP_LEVEL_BLOCK)) {
    for (const [name, value] of declarations(body)) {
      blocks[selector].set(name, value)
    }
  }
  if (!blocks["@theme inline"].has("--color-background") || !blocks[":root"].has("--background") || !blocks[".dark"].has("--background")) {
    throw new Error(`Missing mobile theme colors in ${WEB_CSS}`)
  }
  const dark = new Map([...blocks[":root"], ...blocks[".dark"]])
  const theme = [...blocks["@theme inline"]].map(([name, value]) => `  ${name}: ${value};`)
  const generated = [
    `/* Generated from caudra-serve/web/src/theme.css by web-theme.js. Do not edit. */`,
    `@theme inline {\n${theme.join("\n")}\n}`,
    `@layer theme {\n  :root {\n${block("@variant light", blocks[":root"])}\n${block("@variant dark", dark)}\n  }\n}\n`,
  ].join("\n\n")
  fs.mkdirSync(path.dirname(OUTPUT), { recursive: true })
  if (!fs.existsSync(OUTPUT) || fs.readFileSync(OUTPUT, "utf8") !== generated) {
    fs.writeFileSync(OUTPUT, generated)
  }
}

module.exports = { writeWebTheme }
