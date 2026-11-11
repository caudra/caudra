import { PlugIcon } from "lucide-react"
import { createElement, type ComponentProps, type ComponentType } from "react"
import { siGithub, siJira, type SimpleIcon } from "simple-icons"

type IconProps = Omit<ComponentProps<"svg">, "children" | "viewBox"> & { size?: number | string }

const LOGO_VIEW_BOX = "0 0 24 24"
const DEFAULT_SIZE = 24
const ICONS: Record<string, ComponentType<IconProps>> = { github: logo(siGithub), jira: logo(siJira) }
export const ISSUE_REPOSITORY_REQUIRED = "Select a worktree with a GitHub repository on this connection's host to find issues."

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

export function issueNeedsRepository(id: string): boolean {
  return id === "github"
}

export function integrationIcon(id: string): ComponentType<IconProps> {
  return ICONS[id] ?? PlugIcon
}
