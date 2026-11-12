import { PlugIcon } from "lucide-react"
import { createElement, type ComponentProps, type ComponentType } from "react"
import { siGithub, siGitlab, siJira, type SimpleIcon } from "simple-icons"

type IconProps = Omit<ComponentProps<"svg">, "children" | "viewBox"> & { size?: number | string }

const LOGO_VIEW_BOX = "0 0 24 24"
const DEFAULT_SIZE = 24
const ICONS: Record<string, ComponentType<IconProps>> = { github: logo(siGithub), gitlab: logo(siGitlab), jira: logo(siJira) }

function logo(icon: SimpleIcon): ComponentType<IconProps> {
  const Logo = ({ size = DEFAULT_SIZE, ...props }: IconProps) =>
    createElement(
      "svg",
      { viewBox: LOGO_VIEW_BOX, width: size, height: size, "aria-hidden": true, ...props },
      createElement("path", { d: icon.path, fill: "currentColor" }),
    )
  Logo.displayName = `${icon.title}Logo`
  return Logo
}

export function integrationIcon(id: string): ComponentType<IconProps> {
  return ICONS[id] ?? PlugIcon
}
