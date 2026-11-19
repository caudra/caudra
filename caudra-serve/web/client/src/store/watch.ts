import type { StateCreator } from "zustand/vanilla"

import { connectObserver, type ObserverChannel } from "@/acp/observe"
import type { ChatEvent } from "@/chat/types"
import type { CommissionView } from "@/inbox/api"
import { placeOf, INITIAL_WATCH, updateWatch, type Watch, type WatchEffect, type WatchModel, type WatchMsg, type WatchScope } from "@/watch/machine"
import type { AppState } from "@/store"
import { failure, socketTicket, type ChatDeps } from "@/store/chat-runtime"

export interface WatchState {
  /** The commission whose work the owner watches, read-only, or null. */
  watching: Watch | null
  /** Opens the live view of commission `id`, or reads it again when it is the one shown. */
  watchCommission: (id: string) => void
  /** Shows only the commission's part of the session, or the whole conversation. */
  scopeWatch: (scope: WatchScope) => void
  /** Closes the view. The work goes on. */
  closeWatch: () => void
  /** Tells the view the hub's latest word on the commission it shows. */
  heardCommission: (view: CommissionView) => void
}

/** Runs the live view's update: keeps its model, publishes what it shows, and
 * runs its effects on sockets of its own, never the chat's. */
export function createWatchSlice(deps: Pick<ChatDeps, "fetch" | "storage" | "openSocket">): StateCreator<AppState, [], [], WatchState> {
  return (set, get) => {
    let model: WatchModel = INITIAL_WATCH
    const channels = new Map<number, ObserverChannel>()
    const queue: WatchMsg[] = []
    let stepping = false

    function dispatch(msg: WatchMsg) {
      queue.push(msg)
      if (stepping) return
      stepping = true
      try {
        while (queue.length > 0) {
          const next = updateWatch(model, queue.shift()!)
          model = next.model
          if (get().watching !== model.watch) set({ watching: model.watch })
          for (const effect of next.effects) run(effect)
        }
      } finally {
        stepping = false
      }
    }

    async function open(channel: number, target: Extract<WatchEffect, { type: "Open" }>["target"]) {
      try {
        const socket = await deps.openSocket(await socketTicket(deps), target.node, target.instance)
        const heard = (sessionId: string, event: ChatEvent) => dispatch({ type: "Heard", channel, sessionId, event })
        const observer = connectObserver(socket, {
          update: ({ sessionId, update }) => heard(sessionId, { type: "update", update }),
          structured: (notification) => heard(notification.sessionId, { type: "structured", notification }),
          span: (span) => dispatch({ type: "Spanned", channel, span }),
          turnStarted: ({ sessionId, promptId }) => heard(sessionId, { type: "turn-started", promptId }),
          turnEnded: ({ sessionId, promptId, stopReason, error }) => heard(sessionId, { type: "turn-ended", promptId, stopReason, error }),
        })
        channels.set(channel, observer)
        void observer.closed.then(() => {
          channels.delete(channel)
          dispatch({ type: "Closed", channel })
        })
        const features = await observer.initialize()
        if (model.watch?.channel !== channel) {
          observer.close()
          return
        }
        dispatch({ type: "Opened", channel, features })
      } catch (error) {
        dispatch({ type: "OpenFailed", channel, error: failure(error) })
      }
    }

    function run(effect: WatchEffect) {
      switch (effect.type) {
        case "Read":
          get()
            .readCommission(effect.commission)
            .then(
              (view) => dispatch({ type: "Read", view, place: placeOf(view, get().nodeListing) }),
              (error: unknown) => dispatch({ type: "ReadFailed", commission: effect.commission, error: failure(error).message })
            )
          return
        case "Open":
          void open(effect.channel, effect.target)
          return
        case "Observe":
          channels
            .get(effect.channel)
            ?.observe(effect.sessionId, effect.commission)
            .then(
              (observed) => dispatch({ type: "Observed", channel: effect.channel, observed }),
              (error: unknown) => dispatch({ type: "ObserveFailed", channel: effect.channel, error: failure(error) })
            )
          return
        case "Shut":
          channels.get(effect.channel)?.close()
          channels.delete(effect.channel)
          return
      }
    }

    return {
      watching: null,
      watchCommission: (commission) => dispatch({ type: "Watch", commission }),
      scopeWatch: (scope) => dispatch({ type: "Scope", scope }),
      closeWatch: () => dispatch({ type: "Close" }),
      heardCommission: (view) => {
        if (model.watch?.commission === view.id) dispatch({ type: "Read", view, place: placeOf(view, get().nodeListing) })
      },
    }
  }
}
