const path = require("node:path")
const { getDefaultConfig } = require("expo/metro-config")
const { withUniwindConfig } = require("uniwind/metro")

const { writeDomCss } = require("./dom-css")
const { writeWebTheme } = require("./web-theme")

const projectRoot = __dirname
const appModules = path.resolve(projectRoot, "node_modules")
const sharedSource = path.resolve(projectRoot, "../caudra-serve/web/client/src")
/** The web's own modules, which only the DOM components import. */
const webSource = path.resolve(projectRoot, "../caudra-serve/web/src")
/** The web's own packages, after this app's: DOM components reuse its editor and terminal at the versions it pins. */
const webModules = path.resolve(projectRoot, "../caudra-serve/web/node_modules")
const ALIASES = { "@/": sharedSource, "#web/": webSource, "~/": path.resolve(projectRoot, "src") }

const config = getDefaultConfig(projectRoot)

config.watchFolders = [sharedSource, webSource, webModules]

/**
 * A lazy chunk outside the server root is asked for as `/../<dir>/…`, which URL parsing collapses to
 * `/<dir>/…`. Metro reads `bundleEntry` before the path and never normalizes it, so restore the `..` there.
 * Each chunk URL is built from its parent's, so a `bundleEntry` already present belongs to the parent.
 */
const serverRoot = config.server.unstable_serverRoot ?? projectRoot
const collapsedWatchFolders = config.watchFolders.map((folder) => {
  const relative = path.relative(serverRoot, folder)
  return [`${path.resolve("/", relative)}/`, `${relative}/`]
})
const rewriteRequestUrl = config.server.rewriteRequestUrl ?? ((url) => url)
/**
 * A release build carries every module in one bundle, so the dev server serves one too, whatever the app asks for:
 * the debug app asks for `lazy=true` itself. A lazy chunk, such as a highlighter's parser, also carried React
 * Native's setup modules, and loading it reloaded the app.
 */
const LAZY = "lazy"
config.server.rewriteRequestUrl = (requestUrl) => {
  const rewritten = rewriteRequestUrl(requestUrl)
  const url = new URL(rewritten, "http://metro")
  const match = collapsedWatchFolders.find(([collapsed]) => url.pathname.startsWith(collapsed))
  const lazy = url.searchParams.has(LAZY)
  if (!match && !lazy) {
    return rewritten
  }
  if (match) url.searchParams.set("bundleEntry", match[1] + url.pathname.slice(match[0].length))
  if (lazy) url.searchParams.set(LAZY, "false")
  return URL.canParse(rewritten) ? url.href : url.pathname + url.search + url.hash
}
config.resolver.nodeModulesPaths = [appModules, webModules]
config.resolver.disableHierarchicalLookup = true
config.resolver.unstable_enablePackageExports = true
config.resolver.resolveRequest = (context, moduleName, platform) => {
  for (const [prefix, root] of Object.entries(ALIASES)) {
    if (moduleName.startsWith(prefix)) {
      return context.resolveRequest(context, path.join(root, moduleName.slice(prefix.length)), platform)
    }
  }
  /**
   * The app's own packages find the copies nested under them first, as in Node: the root copy can be
   * another major (expo's HMR client nests pretty-format 29, while jest hoists 30 to the root).
   */
  const fromAppPackage = context.originModulePath.startsWith(appModules + path.sep)
  return context.resolveRequest(fromAppPackage ? { ...context, disableHierarchicalLookup: false } : context, moduleName, platform)
}

writeWebTheme()
writeDomCss()

module.exports = withUniwindConfig(config, { cssEntryFile: "./src/global.css", dtsFile: "./src/uniwind-types.d.ts" })
