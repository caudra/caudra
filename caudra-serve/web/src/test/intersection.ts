import { act } from "react"

/** An `IntersectionObserver` a test tells what intersects. */
export class FakeObserver {
  static live = new Set<FakeObserver>()
  targets: Element[] = []
  callback: IntersectionObserverCallback
  options: IntersectionObserverInit
  constructor(callback: IntersectionObserverCallback, options: IntersectionObserverInit = {}) {
    this.callback = callback
    this.options = options
    FakeObserver.live.add(this)
  }
  observe(target: Element) {
    this.targets.push(target)
  }
  disconnect() {
    FakeObserver.live.delete(this)
  }
  report(isIntersecting: boolean) {
    const entries = this.targets.map((target) => ({ target, isIntersecting }) as IntersectionObserverEntry)
    act(() => this.callback(entries, this as unknown as IntersectionObserver))
  }
  /** Tells every observer of an element inside `container` whether it is in view. */
  static reportWithin(container: Element, isIntersecting: boolean) {
    for (const observer of [...FakeObserver.live]) {
      if (observer.targets.some((target) => container.contains(target))) observer.report(isIntersecting)
    }
  }
}

const native = globalThis.IntersectionObserver

/** Puts `FakeObserver` in place of the browser's observer, until `restore`. */
export function fakeIntersections() {
  FakeObserver.live.clear()
  globalThis.IntersectionObserver = FakeObserver as unknown as typeof IntersectionObserver
}

export function restoreIntersections() {
  globalThis.IntersectionObserver = native
}
