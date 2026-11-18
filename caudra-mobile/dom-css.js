const { execFileSync } = require("node:child_process")
const fs = require("node:fs")
const path = require("node:path")

const WEB_SOURCE = path.resolve(__dirname, "../caudra-serve/web/src")
const WEB_CSS = path.join(WEB_SOURCE, "index.css")
const SHARED_SOURCE = path.resolve(__dirname, "../caudra-serve/web/client/src")
const DOM_SOURCE = path.resolve(__dirname, "src/dom")
const OUTPUT = path.join(DOM_SOURCE, "web.css")
const EVERY_FILE = "**/*"
const HEADER = "/* Generated from caudra-serve/web/src/index.css by dom-css.js. Do not edit. */\n"

/** Tailwind's build of the web's stylesheet, with every class the web and the app's DOM components name. */
async function buildDomCss() {
  const { compile, optimize } = require("@tailwindcss/node")
  const { Scanner } = require("@tailwindcss/oxide")
  const compiler = await compile(fs.readFileSync(WEB_CSS, "utf8"), { base: WEB_SOURCE, onDependency: () => undefined })
  const scanner = new Scanner({
    sources: [
      ...compiler.sources,
      { base: WEB_SOURCE, pattern: EVERY_FILE, negated: false },
      { base: SHARED_SOURCE, pattern: EVERY_FILE, negated: false },
      { base: DOM_SOURCE, pattern: EVERY_FILE, negated: false },
    ],
  })
  const css = HEADER + optimize(compiler.build(scanner.scan()), { file: OUTPUT }).code
  if (!fs.existsSync(OUTPUT) || fs.readFileSync(OUTPUT, "utf8") !== css) {
    fs.writeFileSync(OUTPUT, css)
  }
}

/**
 * DOM components load the web's widgets, which need the web's Tailwind classes and theme. Metro's CSS
 * support runs no PostCSS, so build it when Metro starts. The build is async and Metro's config is not.
 */
function writeDomCss() {
  execFileSync(process.execPath, [__filename], { stdio: "inherit" })
}

if (require.main === module) {
  buildDomCss().catch((error) => {
    console.error(error)
    process.exit(1)
  })
}

module.exports = { writeDomCss }
