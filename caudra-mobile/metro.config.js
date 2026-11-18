const path = require("node:path")
const { getDefaultConfig } = require("expo/metro-config")
const { withUniwindConfig } = require("uniwind/metro")

const { writeDomCss } = require("./dom-css")
const { writeWebTheme } = require("./web-theme")

const projectRoot = __dirname
const webSource = path.resolve(projectRoot, "../caudra-serve/web/src")
/** The web's own packages, after this app's: DOM components reuse its editor and terminal at the versions it pins. */
const webModules = path.resolve(projectRoot, "../caudra-serve/web/node_modules")
const ALIASES = { "@/": webSource, "~/": path.resolve(projectRoot, "src") }

const config = getDefaultConfig(projectRoot)

config.watchFolders = [webSource, webModules]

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
config.server.rewriteRequestUrl = (requestUrl) => {
  const rewritten = rewriteRequestUrl(requestUrl)
  const url = new URL(rewritten, "http://metro")
  const match = collapsedWatchFolders.find(([collapsed]) => url.pathname.startsWith(collapsed))
  if (!match) {
    return rewritten
  }
  url.searchParams.set("bundleEntry", match[1] + url.pathname.slice(match[0].length))
  return URL.canParse(rewritten) ? url.href : url.pathname + url.search + url.hash
}
config.resolver.nodeModulesPaths = [path.resolve(projectRoot, "node_modules"), webModules]
config.resolver.disableHierarchicalLookup = true
config.resolver.unstable_enablePackageExports = true
config.resolver.resolveRequest = (context, moduleName, platform) => {
  for (const [prefix, root] of Object.entries(ALIASES)) {
    if (moduleName.startsWith(prefix)) {
      return context.resolveRequest(context, path.join(root, moduleName.slice(prefix.length)), platform)
    }
  }
  return context.resolveRequest(context, moduleName, platform)
}

writeWebTheme()
writeDomCss()

module.exports = withUniwindConfig(config, { cssEntryFile: "./src/global.css", dtsFile: "./src/uniwind-types.d.ts" })
