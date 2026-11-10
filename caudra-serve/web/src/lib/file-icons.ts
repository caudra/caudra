import { file, fileExtensions, fileNames, folder, folderExpanded, folderNames, folderNamesExpanded, iconDefinitions, light } from "material-icon-theme/dist/material-icons.json"

const ICON_DIRECTORY = "./../icons/"
const SVG = ".svg"

type Names = Partial<Record<string, string>>

const definitions: Partial<Record<string, { iconPath: string }>> = iconDefinitions

/** The icon a name gets on a dark and on a light background. */
export type IconPair = { dark: string; light: string }

function baseName(path: string): string {
  return path.slice(path.lastIndexOf("/") + 1).toLowerCase()
}

function pick(maps: Names[], key: string): string | undefined {
  for (const map of maps) if (map[key]) return map[key]
}

function fileIn(name: string, names: Names[], extensions: Names[]): string {
  const named = pick(names, name)
  if (named) return named
  for (let dot = name.indexOf("."); dot !== -1; dot = name.indexOf(".", dot + 1)) {
    const icon = pick(extensions, name.slice(dot + 1))
    if (icon) return icon
  }
  return file
}

/** The Material Icon Theme icon for the file at `path`, matched as VS Code
 * does: the whole name, then its extensions from longest to shortest. */
export function fileIcon(path: string): IconPair {
  const name = baseName(path)
  return {
    dark: fileIn(name, [fileNames], [fileExtensions]),
    light: fileIn(name, [light.fileNames, fileNames], [light.fileExtensions, fileExtensions]),
  }
}

/** The Material Icon Theme icon for the folder at `path`, open or closed. */
export function folderIcon(path: string, open: boolean): IconPair {
  const name = baseName(path)
  const fallback = open ? folderExpanded : folder
  const names: Names = open ? folderNamesExpanded : folderNames
  const lightNames: Names = open ? light.folderNamesExpanded : light.folderNames
  return { dark: pick([names], name) ?? fallback, light: pick([lightNames, names], name) ?? fallback }
}

/** The URL of `icon`'s SVG. Cloned icons live in `<name>.clone.svg`. */
export function iconUrl(icon: string): string {
  const stem = definitions[icon]?.iconPath.slice(ICON_DIRECTORY.length, -SVG.length) ?? file
  return new URL(`../../node_modules/material-icon-theme/icons/${stem}.svg`, import.meta.url).href
}
