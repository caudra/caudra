import { ArrowUpIcon, SquareIcon, type LucideIcon } from "lucide-react"
import type { ComponentProps, ReactNode } from "react"

import { Button } from "#web/components/ui/button"
import { Textarea } from "#web/components/ui/textarea"
import { cn } from "#web/lib/utils"

import "./composer.css"

type ActionProps = Omit<ComponentProps<typeof Button>, "children"> & { label: string }

export function ComposerFrame({ leading, children, actions }: { leading?: ReactNode; children: ReactNode; actions: ReactNode }) {
  return (
    <div className="composer-editor @container w-full">
      {leading}
      <div className="composer-field">{children}</div>
      <div className="composer-primary">{actions}</div>
    </div>
  )
}

export function ComposerInput({ className, ...props }: ComponentProps<typeof Textarea>) {
  return <Textarea rows={1} className={cn("composer-input border-0 bg-transparent p-1 shadow-none focus-visible:ring-0", className)} {...props} />
}

export function ComposerAction({ icon: Icon, label, className, ...props }: ActionProps & { icon: LucideIcon }) {
  return (
    <Button type="button" className={cn("h-8 shrink-0 pointer-coarse:h-11", className)} title={label} {...props}>
      <Icon />
      <span data-label>{label}</span>
    </Button>
  )
}

export function ComposerSubmit(props: ActionProps) {
  return <ComposerAction type="submit" icon={ArrowUpIcon} data-keeps-keyboard {...props} />
}

export function ComposerStop({ label, className, ...props }: ActionProps) {
  return (
    <Button type="button" variant="outline" className={cn("size-8 shrink-0 pointer-coarse:size-11", className)} data-keeps-keyboard aria-label={label} title={label} {...props}>
      <SquareIcon className="size-3 fill-current" />
    </Button>
  )
}
