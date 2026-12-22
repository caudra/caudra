import { useId, type ComponentProps } from "react"
import { cn } from "cn"
import { PlusIcon, type LucideIcon } from "lucide-react"

/** What a list shows while it has nothing in it and its first item can be made right there: a dashed card, all of it the
 * button, named by what it does, with a line on why the list is empty. */
export function ActionCard({ icon: Icon = PlusIcon, title, detail, className, ...props }: { icon?: LucideIcon; title: string; detail: string } & Omit<ComponentProps<"button">, "title" | "children">) {
  const id = useId()
  return (
    <button
      type="button"
      aria-labelledby={`${id}-title`}
      aria-describedby={`${id}-detail`}
      className={cn("group flex min-h-11 w-full min-w-0 cursor-pointer items-start gap-2 rounded-lg border border-dashed p-2.5 text-left text-sm outline-none hover:border-muted-foreground/50 hover:bg-accent/40 focus-visible:border-ring focus-visible:ring-2 focus-visible:ring-ring disabled:cursor-default disabled:opacity-60", className)}
      {...props}
    >
      <span aria-hidden className="flex h-5 w-6 shrink-0 items-center justify-center text-muted-foreground group-hover:text-foreground">
        <Icon className="size-4" />
      </span>
      <span className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span id={`${id}-title`} className="font-medium break-words">{title}</span>
        <span id={`${id}-detail`} className="text-xs text-pretty wrap-anywhere text-muted-foreground">{detail}</span>
      </span>
    </button>
  )
}
