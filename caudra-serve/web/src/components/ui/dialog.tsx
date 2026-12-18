import type { ComponentProps } from "react"
import { cn } from "cn"
import { Dialog as DialogPrimitive } from "radix-ui"

import { StickyScope } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { FoldScope, passOverFold, titleText, useFold } from "#web/components/ui/fold"
import { useEscapeFallback } from "#web/components/ui/escape"
import { keepKeyboardDown } from "#web/lib/soft-keyboard"
import { XIcon } from "lucide-react"

function Dialog({
  ...props
}: ComponentProps<typeof DialogPrimitive.Root>) {
  return <DialogPrimitive.Root data-slot="dialog" {...props} />
}

function DialogTrigger({
  ...props
}: ComponentProps<typeof DialogPrimitive.Trigger>) {
  return <DialogPrimitive.Trigger data-slot="dialog-trigger" {...props} />
}

function DialogPortal({
  ...props
}: ComponentProps<typeof DialogPrimitive.Portal>) {
  return <DialogPrimitive.Portal data-slot="dialog-portal" {...props} />
}

function DialogClose({
  ...props
}: ComponentProps<typeof DialogPrimitive.Close>) {
  return <DialogPrimitive.Close data-slot="dialog-close" {...props} />
}

function DialogOverlay({
  className,
  ...props
}: ComponentProps<typeof DialogPrimitive.Overlay>) {
  return (
    <DialogPrimitive.Overlay
      data-slot="dialog-overlay"
      className={cn(
        "fixed inset-0 isolate z-50 bg-black/10 duration-100 supports-backdrop-filter:backdrop-blur-xs data-open:animate-in data-open:fade-in-0 data-closed:animate-out data-closed:fade-out-0",
        className
      )}
      {...props}
    />
  )
}

function DialogContent({
  className,
  children,
  showCloseButton = true,
  foldable = true,
  onOpenAutoFocus,
  onEscapeKeyDown,
  onKeyDown,
  ...props
}: ComponentProps<typeof DialogPrimitive.Content> & {
  showCloseButton?: boolean
  foldable?: boolean
}) {
  const { close, onEscapeKeyDown: escapeKeyDown, onKeyDown: escapeKey } = useEscapeFallback(onEscapeKeyDown)
  const { fold, state, withholds } = useFold(foldable)
  return (
    <DialogPortal>
      <DialogOverlay data-fold={state} />
      <DialogPrimitive.Content
        data-slot="dialog-content"
        data-fold={state}
        className={cn(
          "fixed top-1/2 left-1/2 z-50 flex max-h-[calc(100dvh-2rem)] w-full max-w-[calc(100%-2rem)] -translate-x-1/2 -translate-y-1/2 flex-col gap-4 overflow-hidden rounded-xl bg-popover p-4 text-sm text-popover-foreground ring-1 ring-foreground/10 duration-100 outline-none sm:max-w-sm data-open:animate-in data-open:fade-in-0 data-open:zoom-in-95 data-closed:animate-out data-closed:fade-out-0 data-closed:zoom-out-95",
          className
        )}
        {...props}
        onOpenAutoFocus={(event) => {
          passOverFold(event)
          onOpenAutoFocus?.(event)
          keepKeyboardDown(event)
        }}
        onEscapeKeyDown={escapeKeyDown}
        onKeyDown={(event) => {
          if (!withholds(event)) onKeyDown?.(event)
          escapeKey(event)
        }}
      >
        <FoldScope fold={fold}>{children}</FoldScope>
        <DialogPrimitive.Close ref={close} hidden tabIndex={-1} />
        {showCloseButton && (
          <DialogPrimitive.Close data-slot="dialog-close" data-fold-keep="" asChild>
            <Button
              variant="ghost"
              className="absolute top-2 right-2"
              size="icon-sm"
            >
              <XIcon />
              <span className="sr-only">Close</span>
            </Button>
          </DialogPrimitive.Close>
        )}
      </DialogPrimitive.Content>
    </DialogPortal>
  )
}

function DialogHeader({ className, ...props }: ComponentProps<"div">) {
  return (
    <div
      data-slot="dialog-header"
      className={cn("flex shrink-0 flex-col gap-2 pe-[calc(var(--close-reserve)-0.5rem)]", className)}
      {...props}
    />
  )
}

function DialogBody({ className, children, ...props }: ComponentProps<"div">) {
  return (
    <div
      data-slot="dialog-body"
      className={cn("-mx-4 -my-1 min-h-0 flex-1 overflow-y-auto px-4 py-1 [--sticky-inset:-0.25rem] [--sticky-surface:var(--popover)]", className)}
      {...props}
    >
      <StickyScope>{children}</StickyScope>
    </div>
  )
}

function DialogForm({ className, ...props }: ComponentProps<"form">) {
  return (
    <form
      data-slot="dialog-form"
      className={cn("flex min-h-0 flex-1 flex-col gap-4", className)}
      {...props}
    />
  )
}

function DialogFooter({
  className,
  showCloseButton = false,
  children,
  ...props
}: ComponentProps<"div"> & {
  showCloseButton?: boolean
}) {
  return (
    <div
      data-slot="dialog-footer"
      className={cn(
        "-mx-4 -mb-4 flex shrink-0 flex-col-reverse gap-2 rounded-b-xl border-t bg-muted/50 p-4 sm:flex-row sm:justify-end",
        className
      )}
      {...props}
    >
      {children}
      {showCloseButton && (
        <DialogPrimitive.Close asChild>
          <Button variant="outline">Close</Button>
        </DialogPrimitive.Close>
      )}
    </div>
  )
}

function DialogTitle({
  className,
  asChild,
  children,
  ...props
}: ComponentProps<typeof DialogPrimitive.Title>) {
  return (
    <DialogPrimitive.Title
      data-slot="dialog-title"
      className={cn(
        "font-heading text-base leading-snug font-medium wrap-break-word",
        className
      )}
      asChild={asChild}
      {...props}
    >
      {titleText(children, { asChild, className })}
    </DialogPrimitive.Title>
  )
}

function DialogDescription({
  className,
  ...props
}: ComponentProps<typeof DialogPrimitive.Description>) {
  return (
    <DialogPrimitive.Description
      data-slot="dialog-description"
      className={cn(
        "text-sm text-muted-foreground *:[a]:underline *:[a]:underline-offset-3 *:[a]:hover:text-foreground",
        className
      )}
      {...props}
    />
  )
}

export {
  Dialog,
  DialogBody,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogForm,
  DialogHeader,
  DialogOverlay,
  DialogPortal,
  DialogTitle,
  DialogTrigger,
}
