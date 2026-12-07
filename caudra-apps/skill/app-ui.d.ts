// Declarations for an app's UI: the `@caudra/app-ui` kit and the `window.caudra` bridge. Every
// component passes other props to its element, and `className` adds classes from classes.txt.

declare module "@caudra/app-ui" {
  import type { Component, ComponentProps, ReactNode } from "react"

  /** What a tool call failed with: the tool's error kind, or `denied` (the user declined),
   * `busy` (too many calls in flight), `unavailable` (the app changed or the server could not be reached). */
  export class ToolError extends Error {
    readonly kind: string
    constructor(kind: string, message: string)
  }
  export type Theme = "light" | "dark"
  export type Change = "theme" | "state"
  export interface Caudra {
    /** Calls one of this app's tools. Tools that are not read-only ask the user first. */
    call<T = unknown>(tool: string, input?: unknown): Promise<T>
    readonly theme: Theme
    /** Hears when the theme changes, and when the app's state changed and data read before may be stale. */
    subscribe(listener: (change: Change) => void): () => void
  }

  /** Joins class names, skipping empty ones. */
  export function cx(...classes: (string | false | null | undefined)[]): string
  /** The theme the page shows. */
  export function useTheme(): Theme
  export type ToolData<T> = { data: T | undefined; error: ToolError | null; loading: boolean; reload: () => void }
  /** Calls `tool` with `input` once mounted, again whenever the app's state changes, and on `reload`. */
  export function useTool<T = unknown>(tool: string, input?: unknown): ToolData<T>

  type Gap = 0 | 1 | 2 | 3 | 4 | 6 | 8
  export type StackProps = ComponentProps<"div"> & { gap?: Gap }
  export function Stack(props: StackProps): ReactNode
  export type RowProps = ComponentProps<"div"> & {
    gap?: Gap
    align?: "start" | "center" | "end" | "stretch" | "baseline"
    justify?: "start" | "center" | "end" | "between"
    wrap?: boolean
  }
  export function Row(props: RowProps): ReactNode
  export type TextProps = ComponentProps<"p"> & {
    variant?: "body" | "muted" | "small" | "title" | "heading" | "code"
    as?: "p" | "span" | "h1" | "h2" | "h3" | "code" | "div"
  }
  export function Text(props: TextProps): ReactNode
  export type ButtonProps = ComponentProps<"button"> & {
    variant?: "default" | "secondary" | "outline" | "ghost" | "destructive" | "link"
    size?: "sm" | "default" | "lg" | "icon"
  }
  export function Button(props: ButtonProps): ReactNode
  export function Card(props: ComponentProps<"section">): ReactNode
  export function CardHeader(props: ComponentProps<"div">): ReactNode
  export function CardTitle(props: ComponentProps<"h2">): ReactNode
  export function CardDescription(props: ComponentProps<"p">): ReactNode
  export function CardContent(props: ComponentProps<"div">): ReactNode
  export function CardFooter(props: ComponentProps<"div">): ReactNode
  export type BadgeProps = ComponentProps<"span"> & { variant?: "default" | "secondary" | "outline" | "destructive" }
  export function Badge(props: BadgeProps): ReactNode
  export function Input(props: ComponentProps<"input">): ReactNode
  export function Textarea(props: ComponentProps<"textarea">): ReactNode
  export function Select(props: ComponentProps<"select">): ReactNode
  export function Checkbox(props: Omit<ComponentProps<"input">, "type">): ReactNode
  export function Label(props: ComponentProps<"label">): ReactNode
  export function Separator(props: ComponentProps<"hr">): ReactNode
  export function Table(props: ComponentProps<"table">): ReactNode
  export function TableHeader(props: ComponentProps<"thead">): ReactNode
  export function TableBody(props: ComponentProps<"tbody">): ReactNode
  export function TableRow(props: ComponentProps<"tr">): ReactNode
  export function TableHead(props: ComponentProps<"th">): ReactNode
  export function TableCell(props: ComponentProps<"td">): ReactNode
  export function Spinner(props: ComponentProps<"span"> & { label?: string }): ReactNode
  export type AlertProps = Omit<ComponentProps<"div">, "title"> & { variant?: "default" | "destructive"; title?: ReactNode }
  export function Alert(props: AlertProps): ReactNode
  /** Shows `fallback` with what failed when its children throw while rendering. */
  export class ErrorBoundary extends Component<{ children?: ReactNode; fallback?: (error: Error) => ReactNode; onError?: (error: Error) => void }> {}
}

interface Window {
  caudra: import("@caudra/app-ui").Caudra
}
