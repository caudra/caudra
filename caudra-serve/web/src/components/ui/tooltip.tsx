"use client"

import * as React from "react"
import { cn } from "cn"
import { Tooltip as TooltipPrimitive } from "radix-ui"

import { passOnEscape } from "#web/components/ui/escape"
import { HOVER_DELAY_MS, HoverIntent, useHoverIntent } from "#web/hooks/use-hover"

const CLOSED = "closed"

function TooltipProvider({
  delayDuration = HOVER_DELAY_MS,
  ...props
}: React.ComponentProps<typeof TooltipPrimitive.Provider>) {
  return (
    <TooltipPrimitive.Provider
      data-slot="tooltip-provider"
      delayDuration={delayDuration}
      skipDelayDuration={0}
      {...props}
    />
  )
}

function Tooltip({
  open, defaultOpen, onOpenChange,
  ...props
}: React.ComponentProps<typeof TooltipPrimitive.Root>) {
  const hover = useHoverIntent({ open, defaultOpen, onOpenChange })
  return <HoverIntent value={hover.intent}><TooltipPrimitive.Root data-slot="tooltip" {...props} {...hover.root} /></HoverIntent>
}

function TooltipTrigger({
  ...props
}: React.ComponentProps<typeof TooltipPrimitive.Trigger>) {
  const intent = React.useContext(HoverIntent)
  return <TooltipPrimitive.Trigger data-slot="tooltip-trigger" {...props}
    onPointerMove={event => { intent?.(event.pointerType !== "touch" && !event.buttons); props.onPointerMove?.(event) }}
    onPointerLeave={event => { intent?.(false); props.onPointerLeave?.(event) }}
    onPointerDown={event => { intent?.(false); props.onPointerDown?.(event) }}
    onFocus={event => { intent?.(true); props.onFocus?.(event) }}
    onBlur={event => { intent?.(false); props.onBlur?.(event) }} />
}

function TooltipContent({
  className,
  sideOffset = 0,
  children,
  ...props
}: React.ComponentProps<typeof TooltipPrimitive.Content>) {
  const content = React.useRef<HTMLDivElement>(null)
  return (
    <TooltipPrimitive.Portal>
      <TooltipPrimitive.Content
        ref={content}
        onEscapeKeyDown={(event) => (!content.current || content.current.dataset.state === CLOSED) && passOnEscape(event)}
        data-slot="tooltip-content"
        sideOffset={sideOffset}
        className={cn(
          "z-50 inline-flex w-fit max-w-xs origin-(--radix-tooltip-content-transform-origin) items-center gap-1.5 rounded-md bg-foreground px-3 py-1.5 text-xs text-background has-data-[slot=kbd]:pr-1.5 data-[side=bottom]:slide-in-from-top-2 data-[side=left]:slide-in-from-right-2 data-[side=right]:slide-in-from-left-2 data-[side=top]:slide-in-from-bottom-2 **:data-[slot=kbd]:relative **:data-[slot=kbd]:isolate **:data-[slot=kbd]:z-50 **:data-[slot=kbd]:rounded-sm data-[state=delayed-open]:animate-in data-[state=delayed-open]:fade-in-0 data-[state=delayed-open]:zoom-in-95 data-open:animate-in data-open:fade-in-0 data-open:zoom-in-95 data-closed:animate-out data-closed:fade-out-0 data-closed:zoom-out-95",
          className
        )}
        {...props}
      >
        {children}
        <TooltipPrimitive.Arrow className="z-50 size-2.5 translate-y-[calc(-50%_-_2px)] rotate-45 rounded-[2px] bg-foreground fill-foreground" />
      </TooltipPrimitive.Content>
    </TooltipPrimitive.Portal>
  )
}

export { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger }
