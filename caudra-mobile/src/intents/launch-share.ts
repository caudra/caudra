let settle: (shared: boolean) => void = () => undefined

/** Settles once the inbox has taken what another app shared before this process started: true when it took a share. */
export const sharedAtLaunch = new Promise<boolean>((resolve) => {
  settle = resolve
})

export function tookLaunchShare(shared: boolean) {
  settle(shared)
}
