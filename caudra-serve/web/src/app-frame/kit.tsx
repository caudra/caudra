import { Component, useCallback, useEffect, useState, useSyncExternalStore, type ComponentProps, type ReactNode } from "react"

const NO_BRIDGE = "No Caudra page hosts this frame."
const NO_CHANGES = () => {}

/** What a tool call failed with: `kind` is the server's error kind, or `denied`, `busy`, `unavailable`. */
export class ToolError extends Error {
  readonly kind: string

  constructor(kind: string, message: string) {
    super(message)
    this.name = "ToolError"
    this.kind = kind
  }
}

export type Theme = "light" | "dark"
export type Change = "theme" | "state"

/** The bridge `mount` installs as `window.caudra`. */
export interface Caudra {
  call<T = unknown>(tool: string, input?: unknown): Promise<T>
  readonly theme: Theme
  subscribe(listener: (change: Change) => void): () => void
}

/** The bridge, absent outside a frame `mount` started. */
function bridge(): Caudra | undefined {
  return (globalThis as { caudra?: Caudra }).caudra
}

/** Joins class names, skipping empty ones. */
export function cx(...classes: (string | false | null | undefined)[]): string {
  return classes.filter(Boolean).join(" ")
}

/** The theme the page shows, which changes with it. */
export function useTheme(): Theme {
  const subscribe = useCallback((notify: () => void) => bridge()?.subscribe((change) => change === "theme" && notify()) ?? NO_CHANGES, [])
  return useSyncExternalStore(subscribe, () => bridge()?.theme ?? "light")
}

export type ToolData<T> = { data: T | undefined; error: ToolError | null; loading: boolean; reload: () => void }

/** Calls `tool` with `input` once mounted, again whenever the app's state changes, and on `reload`. Pass a stable
 * `input` (a constant, or `useMemo`), or one serialised the same each render. */
export function useTool<T = unknown>(tool: string, input: unknown = {}): ToolData<T> {
  const key = JSON.stringify(input)
  const [data, setData] = useState<T | undefined>(undefined)
  const [error, setError] = useState<ToolError | null>(null)
  const [loading, setLoading] = useState(true)
  const [round, setRound] = useState(0)
  const reload = useCallback(() => setRound((value) => value + 1), [])
  useEffect(() => bridge()?.subscribe((change) => change === "state" && reload()), [reload])
  useEffect(() => {
    let current = true
    setLoading(true)
    const caudra = bridge()
    const called = caudra ? caudra.call<T>(tool, JSON.parse(key)) : Promise.reject(new ToolError("unavailable", NO_BRIDGE))
    called.then(
      (value) => {
        if (!current) return
        setData(value)
        setError(null)
        setLoading(false)
      },
      (reason: unknown) => {
        if (!current) return
        setError(reason instanceof ToolError ? reason : new ToolError("error", String(reason)))
        setLoading(false)
      }
    )
    return () => {
      current = false
    }
  }, [tool, key, round])
  return { data, error, loading, reload }
}

type Gap = 0 | 1 | 2 | 3 | 4 | 6 | 8
const GAPS: Record<Gap, string> = { 0: "gap-0", 1: "gap-1", 2: "gap-2", 3: "gap-3", 4: "gap-4", 6: "gap-6", 8: "gap-8" }
const ALIGN = { start: "items-start", center: "items-center", end: "items-end", stretch: "items-stretch", baseline: "items-baseline" } as const
const JUSTIFY = { start: "justify-start", center: "justify-center", end: "justify-end", between: "justify-between" } as const

export type StackProps = ComponentProps<"div"> & { gap?: Gap }
/** Children in a column. */
export function Stack({ gap = 2, className, ...props }: StackProps) {
  return <div className={cx("flex flex-col", GAPS[gap], className)} {...props} />
}

export type RowProps = ComponentProps<"div"> & { gap?: Gap; align?: keyof typeof ALIGN; justify?: keyof typeof JUSTIFY; wrap?: boolean }
/** Children in a row. */
export function Row({ gap = 2, align = "center", justify = "start", wrap = false, className, ...props }: RowProps) {
  return <div className={cx("flex flex-row", GAPS[gap], ALIGN[align], JUSTIFY[justify], wrap && "flex-wrap", className)} {...props} />
}

const TEXT = {
  body: "text-sm",
  muted: "text-sm text-muted-foreground",
  small: "text-xs text-muted-foreground",
  title: "text-lg font-semibold",
  heading: "text-base font-semibold",
  code: "rounded bg-muted px-1 py-0.5 font-mono text-xs",
} as const
export type TextProps = ComponentProps<"p"> & { variant?: keyof typeof TEXT; as?: "p" | "span" | "h1" | "h2" | "h3" | "code" | "div" }
export function Text({ variant = "body", as: Tag = "p", className, ...props }: TextProps) {
  return <Tag className={cx(TEXT[variant], className)} {...props} />
}

const BUTTON = {
  default: "bg-primary text-primary-foreground hover:bg-primary/80",
  secondary: "bg-secondary text-secondary-foreground hover:bg-secondary/80",
  outline: "border-border bg-background hover:bg-muted",
  ghost: "hover:bg-muted",
  destructive: "bg-destructive/10 text-destructive hover:bg-destructive/20",
  link: "text-primary underline-offset-4 hover:underline",
} as const
const BUTTON_SIZE = { sm: "h-7 px-2.5 text-xs", default: "h-8 px-3 text-sm", lg: "h-9 px-4 text-sm", icon: "size-8" } as const
export type ButtonProps = ComponentProps<"button"> & { variant?: keyof typeof BUTTON; size?: keyof typeof BUTTON_SIZE }
export function Button({ variant = "default", size = "default", type = "button", className, ...props }: ButtonProps) {
  return (
    <button
      type={type}
      className={cx(
        "inline-flex shrink-0 cursor-pointer items-center justify-center gap-1.5 rounded-lg border border-transparent font-medium whitespace-nowrap transition-colors outline-none focus-visible:ring-3 focus-visible:ring-ring/50 disabled:pointer-events-none disabled:opacity-50",
        BUTTON[variant],
        BUTTON_SIZE[size],
        className
      )}
      {...props}
    />
  )
}

export function Card({ className, ...props }: ComponentProps<"section">) {
  return <section className={cx("flex flex-col gap-4 rounded-xl border bg-card py-4 text-card-foreground shadow-sm", className)} {...props} />
}
export function CardHeader({ className, ...props }: ComponentProps<"div">) {
  return <div className={cx("flex flex-col gap-1 px-4", className)} {...props} />
}
export function CardTitle({ className, ...props }: ComponentProps<"h2">) {
  return <h2 className={cx("text-base font-semibold", className)} {...props} />
}
export function CardDescription({ className, ...props }: ComponentProps<"p">) {
  return <p className={cx("text-sm text-muted-foreground", className)} {...props} />
}
export function CardContent({ className, ...props }: ComponentProps<"div">) {
  return <div className={cx("px-4", className)} {...props} />
}
export function CardFooter({ className, ...props }: ComponentProps<"div">) {
  return <div className={cx("flex items-center gap-2 px-4", className)} {...props} />
}

const BADGE = {
  default: "bg-primary text-primary-foreground",
  secondary: "bg-secondary text-secondary-foreground",
  outline: "border-border text-foreground",
  destructive: "bg-destructive/10 text-destructive",
} as const
export type BadgeProps = ComponentProps<"span"> & { variant?: keyof typeof BADGE }
export function Badge({ variant = "default", className, ...props }: BadgeProps) {
  return <span className={cx("inline-flex w-fit shrink-0 items-center gap-1 rounded-full border border-transparent px-2 py-0.5 text-xs font-medium whitespace-nowrap", BADGE[variant], className)} {...props} />
}

const FIELD = "w-full min-w-0 rounded-lg border border-input bg-transparent px-2.5 text-sm outline-none placeholder:text-muted-foreground focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50"
export function Input({ className, ...props }: ComponentProps<"input">) {
  return <input className={cx(FIELD, "h-8 py-1", className)} {...props} />
}
export function Textarea({ className, ...props }: ComponentProps<"textarea">) {
  return <textarea className={cx(FIELD, "min-h-16 py-2", className)} {...props} />
}
export function Select({ className, ...props }: ComponentProps<"select">) {
  return <select className={cx(FIELD, "h-8 py-1", className)} {...props} />
}
export function Checkbox({ className, ...props }: Omit<ComponentProps<"input">, "type">) {
  return <input type="checkbox" className={cx("size-4 accent-primary", className)} {...props} />
}
export function Label({ className, ...props }: ComponentProps<"label">) {
  return <label className={cx("flex items-center gap-2 text-sm font-medium", className)} {...props} />
}
export function Separator({ className, ...props }: ComponentProps<"hr">) {
  return <hr className={cx("border-0 border-t border-border", className)} {...props} />
}

export function Table({ className, ...props }: ComponentProps<"table">) {
  return (
    <div className="w-full overflow-x-auto">
      <table className={cx("w-full caption-bottom text-sm", className)} {...props} />
    </div>
  )
}
export function TableHeader({ className, ...props }: ComponentProps<"thead">) {
  return <thead className={cx("border-b", className)} {...props} />
}
export function TableBody({ className, ...props }: ComponentProps<"tbody">) {
  return <tbody className={className} {...props} />
}
export function TableRow({ className, ...props }: ComponentProps<"tr">) {
  return <tr className={cx("border-b last:border-0 hover:bg-muted/50", className)} {...props} />
}
export function TableHead({ className, ...props }: ComponentProps<"th">) {
  return <th className={cx("h-9 px-2 text-left align-middle font-medium whitespace-nowrap text-muted-foreground", className)} {...props} />
}
export function TableCell({ className, ...props }: ComponentProps<"td">) {
  return <td className={cx("p-2 align-middle", className)} {...props} />
}

export function Spinner({ className, label = "Loading", ...props }: ComponentProps<"span"> & { label?: string }) {
  return <span role="status" aria-label={label} className={cx("inline-block size-4 animate-spin rounded-full border-2 border-current border-r-transparent", className)} {...props} />
}

const ALERT = { default: "bg-card text-card-foreground", destructive: "bg-card text-destructive" } as const
export type AlertProps = Omit<ComponentProps<"div">, "title"> & { variant?: keyof typeof ALERT; title?: ReactNode }
export function Alert({ variant = "default", title, className, children, ...props }: AlertProps) {
  return (
    <div role="alert" className={cx("flex flex-col gap-1 rounded-lg border px-4 py-3 text-sm", ALERT[variant], className)} {...props}>
      {title !== undefined && <p className="font-medium">{title}</p>}
      {children !== undefined && <div className={variant === "destructive" ? "text-destructive/90" : "text-muted-foreground"}>{children}</div>}
    </div>
  )
}

/** Shows `fallback` with what failed when its children throw while rendering, else its children. */
export class ErrorBoundary extends Component<{ children?: ReactNode; fallback?: (error: Error) => ReactNode; onError?: (error: Error) => void }, { error: Error | null }> {
  override state: { error: Error | null } = { error: null }

  static getDerivedStateFromError(error: unknown) {
    return { error: error instanceof Error ? error : new Error(String(error)) }
  }

  override componentDidCatch(error: unknown) {
    this.props.onError?.(error instanceof Error ? error : new Error(String(error)))
  }

  override render() {
    const { error } = this.state
    if (error === null) return this.props.children
    return this.props.fallback?.(error) ?? <Alert variant="destructive" title="Something went wrong">{error.message}</Alert>
  }
}
