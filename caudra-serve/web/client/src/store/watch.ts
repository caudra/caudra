import type { StateCreator } from "zustand/vanilla"

import { connectObserver, type ObserverChannel } from "@/acp/observe"
import type { ChatEvent } from "@/chat/types"
import type { CommissionView } from "@/inbox/api"
import { once } from "@/lib/once"
import { placeOf, INITIAL_WATCH, updateWatch, type Watch, type WatchEffect, type WatchModel, type WatchMsg, type WatchScope } from "@/watch/machine"
import type { AppState } from "@/store"
import { failure, socketTicket, type ChatDeps } from "@/store/chat-runtime"

type WatchDeps = Pick<ChatDeps, "fetch" | "storage" | "openSocket">

export interface WatchState {
  /** The commission whose work the owner watches in the sheet, read-only, or null. */
  watching: Watch | null
  /** Opens the live view of commission `id`, or reads it again when it is the one shown. */
  watchCommission: (id: string) => void
  /** Shows only the commission's part of the session, or the whole conversation. */
  scopeWatch: (scope: WatchScope) => void
  /** Closes the view. The work goes on. */
  closeWatch: () => void
  /** The live work each commission card shows under it, by commission id. */
  inlineWatches: Record<string, Watch>
  /** Shows the work of commission `id` under its card, read-only, until the
   * returned function stops it. Cards of the same commission share one view. */
  watchInline: (id: string) => () => void
  scopeInlineWatch: (id: string, scope: WatchScope) => void
  /** Tells the views the hub's latest word on the commission one of them shows. */
  heardCommission: (view: CommissionView) => void
}

interface WatchRunner {
  dispatch: (msg: WatchMsg) => void
  heard: (view: CommissionView) => void
}

/** Runs one live view's update: keeps its model, hands what it shows to
 * `publish`, and runs its effects on sockets of its own, never the chat's. */
function watchRunner(deps: WatchDeps, get: () => AppState, publish: (watch: Watch | null) => void): WatchRunner {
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
        const before = model.watch
        const next = updateWatch(model, queue.shift()!)
        model = next.model
        if (model.watch !== before) publish(model.watch)
        for (const effect of next.effects) run(effect)
      }
    } finally {
      stepping = false
    }
  }

  async function open(channel: number, target: Extract<WatchEffect, { type: "Open" }>["target"]) {
    try {
      const ticket = await socketTicket(deps)
      if (model.watch?.channel !== channel) return
      const socket = await deps.openSocket(ticket, target.node, target.instance)
      if (model.watch?.channel !== channel) {
        socket.close()
        return
      }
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
    dispatch,
    heard: (view) => {
      if (model.watch?.commission === view.id && model.watch.view !== view) dispatch({ type: "Read", view, place: placeOf(view, get().nodeListing) })
    },
  }
}

export function createWatchSlice(deps: WatchDeps): StateCreator<AppState, [], [], WatchState> {
  return (set, get) => {
    const sheet = watchRunner(deps, get, (watching) => set({ watching }))
    const inline = new Map<string, { runner: WatchRunner; cards: number }>()

    function publishInline(id: string, watch: Watch | null) {
      const watches = { ...get().inlineWatches }
      if (watch === null) delete watches[id]
      else watches[id] = watch
      set({ inlineWatches: watches })
    }

    return {
      watching: null,
      watchCommission: (commission) => sheet.dispatch({ type: "Watch", commission }),
      scopeWatch: (scope) => sheet.dispatch({ type: "Scope", scope }),
      closeWatch: () => sheet.dispatch({ type: "Close" }),
      inlineWatches: {},
      scopeInlineWatch: (id, scope) => inline.get(id)?.runner.dispatch({ type: "Scope", scope }),
      watchInline: (id) => {
        let shown = inline.get(id)
        if (shown === undefined) {
          shown = { runner: watchRunner(deps, get, (watch) => publishInline(id, watch)), cards: 0 }
          inline.set(id, shown)
          shown.runner.dispatch({ type: "Watch", commission: id })
        }
        shown.cards++
        const held = shown
        return once(() => {
          if (--held.cards > 0) return
          inline.delete(id)
          held.runner.dispatch({ type: "Close" })
        })
      },
      heardCommission: (view) => {
        sheet.heard(view)
        inline.get(view.id)?.runner.heard(view)
      },
    }
  }
}
