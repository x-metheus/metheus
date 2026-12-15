"use client"

import * as React from "react"
import {
  MessageScroller as MessageScrollerPrimitive,
  useMessageScroller,
  useMessageScrollerScrollable,
  useMessageScrollerVisibility,
} from "@shadcn/react/message-scroller"
import { cn } from "cn"

import { Button } from "@/components/ui/button"
import { ArrowDownIcon } from "@/components/icons"
import { useMotionLevel } from "@/lib/MotionProvider"

// A native smooth scroll keeps running when the button's behavior prop changes.
// Remember its destination only until completion or manual scroll input.
type Jump = "start" | "end" | null
const SmoothJump = React.createContext<React.RefObject<Jump> | null>(null)

function MessageScrollerProvider(
  props: React.ComponentProps<typeof MessageScrollerPrimitive.Provider>
) {
  const jump = React.useRef<Jump>(null)
  return <SmoothJump value={jump}><MessageScrollerPrimitive.Provider {...props} /></SmoothJump>
}

function MessageScroller({
  className,
  ...props
}: React.ComponentProps<typeof MessageScrollerPrimitive.Root>) {
  return (
    <MessageScrollerPrimitive.Root
      data-slot="message-scroller"
      className={cn(
        "group/message-scroller relative flex size-full min-h-0 flex-col overflow-hidden",
        className
      )}
      {...props}
    />
  )
}

function MessageScrollerViewport({
  className,
  onScrollEnd,
  onWheel,
  onTouchMove,
  onKeyDown,
  onPointerDown,
  ...props
}: React.ComponentProps<typeof MessageScrollerPrimitive.Viewport>) {
  const jump = React.useContext(SmoothJump)
  function clearJump() {
    if (jump) jump.current = null
  }
  return (
    <MessageScrollerPrimitive.Viewport
      data-slot="message-scroller-viewport"
      onScrollEnd={event => { clearJump(); onScrollEnd?.(event) }}
      onWheel={event => { clearJump(); onWheel?.(event) }}
      onTouchMove={event => { clearJump(); onTouchMove?.(event) }}
      onKeyDown={event => { clearJump(); onKeyDown?.(event) }}
      onPointerDown={event => { clearJump(); onPointerDown?.(event) }}
      className={cn(
        "size-full min-h-0 min-w-0 scroll-fade-b scrollbar-thin scrollbar-gutter-stable overflow-y-auto overscroll-contain contain-content data-autoscrolling:scrollbar-thumb-transparent data-autoscrolling:scrollbar-track-transparent data-pending-scroll:invisible",
        className
      )}
      {...props}
    />
  )
}

function MessageScrollerContent({
  className,
  ...props
}: React.ComponentProps<typeof MessageScrollerPrimitive.Content>) {
  return (
    <MessageScrollerPrimitive.Content
      data-slot="message-scroller-content"
      className={cn("flex h-max min-h-full flex-col gap-8", className)}
      {...props}
    />
  )
}

function MessageScrollerItem({
  className,
  scrollAnchor = false,
  ...props
}: React.ComponentProps<typeof MessageScrollerPrimitive.Item>) {
  return (
    <MessageScrollerPrimitive.Item
      data-slot="message-scroller-item"
      scrollAnchor={scrollAnchor}
      // WebKit needs actual row heights for scroll anchoring. Paint containment also clips card rings.
      className={cn("min-w-0 shrink-0", className)}
      {...props}
    />
  )
}

function MessageScrollerButton({
  direction = "end",
  behavior = "smooth",
  onClick,
  className,
  children,
  render,
  variant = "secondary",
  size = "icon-sm",
  ...props
}: React.ComponentProps<typeof MessageScrollerPrimitive.Button> &
  Pick<React.ComponentProps<typeof Button>, "variant" | "size">) {
  const jump = React.useContext(SmoothJump)
  const level = useMotionLevel()
  const { scrollToStart, scrollToEnd } = useMessageScroller()
  const scrollBehavior = level === "full" ? behavior : "instant"
  React.useLayoutEffect(() => {
    if (level === "full" || jump?.current !== direction) return
    jump.current = null
    const finish = direction === "start" ? scrollToStart : scrollToEnd
    finish({ behavior: "instant" })
  }, [direction, jump, level, scrollToStart, scrollToEnd])

  return (
    <MessageScrollerPrimitive.Button
      data-slot="message-scroller-button"
      data-direction={direction}
      data-variant={variant}
      data-size={size}
      direction={direction}
      behavior={scrollBehavior}
      onClick={event => {
        onClick?.(event)
        if (jump && !event.defaultPrevented) jump.current = scrollBehavior === "smooth" ? direction : null
      }}
      className={cn(
        "absolute inset-s-1/2 -translate-x-1/2 border-border bg-background text-foreground transition-[translate,scale,opacity] duration-(--motion-normal) hover:bg-muted hover:text-foreground data-[active=false]:pointer-events-none motion-full:data-[active=false]:scale-95 data-[active=false]:opacity-0 data-[active=false]:duration-(--motion-slow) data-[active=false]:ease-(--motion-exit) data-[active=true]:translate-y-0 data-[active=true]:scale-100 data-[active=true]:opacity-100 data-[active=true]:ease-(--motion-enter) data-[direction=end]:bottom-4 motion-full:data-[direction=end]:data-[active=false]:translate-y-full data-[direction=start]:top-4 motion-full:data-[direction=start]:data-[active=false]:-translate-y-full rtl:translate-x-1/2 data-[direction=start]:[&_svg]:rotate-180",
        className
      )}
      render={render ?? <Button variant={variant} size={size} />}
      {...props}
    >
      {children ?? (
        <>
          <ArrowDownIcon
          />
          <span className="sr-only">
            {direction === "end" ? "Scroll to end" : "Scroll to start"}
          </span>
        </>
      )}
    </MessageScrollerPrimitive.Button>
  )
}

export {
  MessageScrollerProvider,
  MessageScroller,
  MessageScrollerViewport,
  MessageScrollerContent,
  MessageScrollerItem,
  MessageScrollerButton,
  useMessageScroller,
  useMessageScrollerScrollable,
  useMessageScrollerVisibility,
}
