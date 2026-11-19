const { withDangerousMod } = require("expo/config-plugins")
const { readFileSync } = require("node:fs")
const { mkdir, writeFile } = require("node:fs/promises")
const { join } = require("node:path")

const FAVICON = join(__dirname, "../../caudra-serve/web/public/favicon.svg")
const RESOURCES = "modules/push/android/src/main/res"
const ICON = "ic_stat_caudra"
const TRACKER = "ic_progress_caudra"
const ACCENT = "caudra_accent"
const LIT = "#f5f5f2"
const CURSOR = "#315bff"
const WHITE = "#FFFFFFFF"
const ICON_DP = 24

function cells(svg, fill) {
  const path = svg.match(new RegExp(`<path fill="${fill}" d="([^"]+)"`))
  if (path === null) throw new Error(`favicon.svg has no ${fill} cells`)
  return path[1]
}

function vector([width, height], paths) {
  const body = paths.map(([fill, data]) => `  <path android:fillColor="${fill}" android:pathData="${data}" />`).join("\n")
  return `<vector xmlns:android="http://schemas.android.com/apk/res/android"
    android:width="${ICON_DP}dp"
    android:height="${ICON_DP}dp"
    android:viewportWidth="${width}"
    android:viewportHeight="${height}">
${body}
</vector>
`
}

/** From the favicon: its lit cells and cursor as a white status bar glyph, the whole favicon in color for the
 * live card's progress tracker, and the cursor's color as the accent. */
function notificationResources(svg) {
  const viewBox = svg.match(/viewBox="0 0 (\d+) (\d+)"/)
  if (viewBox === null) throw new Error("favicon.svg has no viewBox")
  const size = [viewBox[1], viewBox[2]]
  const background = svg.match(/<rect width="\d+" height="\d+" fill="(#[0-9a-f]+)"\/>/i)
  if (background === null) throw new Error("favicon.svg has no background")
  const colored = [...svg.matchAll(/<path fill="(#[0-9a-f]+)" d="([^"]+)"/gi)].map(([, fill, data]) => [fill, data])
  return {
    icon: vector(size, [[WHITE, cells(svg, LIT) + cells(svg, CURSOR)]]),
    tracker: vector(size, [[background[1], `M0 0h${size[0]}v${size[1]}h-${size[0]}z`], ...colored]),
    colors: `<resources>\n  <color name="${ACCENT}">${CURSOR}</color>\n</resources>\n`,
  }
}

module.exports = function withNotificationIcon(config) {
  return withDangerousMod(config, ["android", async (config) => {
    const root = join(config.modRequest.projectRoot, RESOURCES)
    const { icon, tracker, colors } = notificationResources(readFileSync(FAVICON, "utf8"))
    await Promise.all([mkdir(join(root, "drawable"), { recursive: true }), mkdir(join(root, "values"), { recursive: true })])
    await Promise.all([
      writeFile(join(root, "drawable", `${ICON}.xml`), icon),
      writeFile(join(root, "drawable", `${TRACKER}.xml`), tracker),
      writeFile(join(root, "values", `${ACCENT}.xml`), colors),
    ])
    return config
  }])
}
module.exports.notificationResources = notificationResources
