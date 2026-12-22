import { initWasm, Resvg } from "@resvg/resvg-wasm"
import { mkdir, rm } from "node:fs/promises"
import { join } from "node:path"
import { fileIcon, folderIcon, iconUrl, type IconPair } from "../../../caudra-serve/web/src/lib/file-icons"
import theme from "../../../caudra-serve/web/node_modules/material-icon-theme/dist/material-icons.json"
import web from "../../../caudra-serve/web/package.json"
import installed from "../../../caudra-serve/web/node_modules/material-icon-theme/package.json"

const pixels = 72
const output = join(process.argv[2], "file-icons")
const ids = new Map<string, number>()

function id(name: string) {
  if (!ids.has(name)) ids.set(name, ids.size)
  return ids.get(name)!
}

function pair(icon: IconPair) {
  return [id(icon.dark), id(icon.light)]
}

function mappings(key: "fileNames" | "fileExtensions" | "folderNames" | "folderNamesExpanded", resolve: (name: string) => IconPair) {
  const keys = new Set([...Object.keys(theme[key]), ...Object.keys(theme.light[key])])
  return Object.fromEntries([...keys].filter(name => name === name.toLowerCase() && !name.includes("/"))
    .map(name => [name, pair(resolve(name))]))
}

if (installed.version !== web.devDependencies["material-icon-theme"]) throw Error("Install the locked web dependencies before generating file icons.")
const index = {
  file: pair(fileIcon("")), folder: pair(folderIcon("", false)), open: pair(folderIcon("", true)),
  names: mappings("fileNames", fileIcon),
  extensions: mappings("fileExtensions", extension => fileIcon(`_.${extension}`)),
  folders: mappings("folderNames", name => folderIcon(name, false)),
  expanded: mappings("folderNamesExpanded", name => folderIcon(name, true)),
}

await initWasm(await Bun.file(import.meta.resolveSync("@resvg/resvg-wasm/index_bg.wasm")).arrayBuffer())
await rm(output, { recursive: true, force: true })
await mkdir(output, { recursive: true })
for (const [name, number] of ids) {
  const source = await Bun.file(new URL(iconUrl(name))).text()
  const svg = new Resvg(source, { fitTo: { mode: "width", value: pixels } })
  const image = svg.render()
  await Bun.write(join(output, `${number}.png`), image.asPng())
  image.free()
  svg.free()
}
await Bun.write(join(output, "LICENSE"), Bun.file(new URL("../../../caudra-serve/web/node_modules/material-icon-theme/LICENSE", import.meta.url)))
await Bun.write(join(output, "index.json"), JSON.stringify(index))
