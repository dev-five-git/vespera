import type { Ref } from 'react'

// Joins a caller's ref with a component's own ref so that neither replaces the
// other. Every ref receives the node on attach. A callback ref that returns a
// cleanup stops React from calling it with null on detach, so the composed
// cleanup forwards the detach to each ref: to its cleanup, or to ref(null) when
// it has none (what React would have done).
//
// A wrapper that merges refs without forwarding cleanups (e.g. the
// `mergeRefs` of @devup-ui/components' Input) drops the returned cleanup and
// calls the composed ref with null instead, so a null call runs the pending
// detaches of the last attach. Each attach's detaches run at most once.
export function composeRefs<T>(
  ...refs: (Ref<T> | undefined)[]
): (node: T | null) => () => void {
  let pending: (() => void) | null = null
  return (node) => {
    if (node === null) {
      if (pending) {
        pending()
      } else {
        for (const ref of refs) {
          if (typeof ref === 'function') ref(null)
          else if (ref) ref.current = null
        }
      }
      return () => {}
    }
    const detaches: (() => void)[] = []
    for (const ref of refs) {
      if (!ref) continue
      if (typeof ref === 'function') {
        const cleanup: unknown = ref(node)
        detaches.push(
          typeof cleanup === 'function'
            ? (cleanup as () => void)
            : () => {
                ref(null)
              },
        )
      } else {
        ref.current = node
        detaches.push(() => {
          ref.current = null
        })
      }
    }
    const detach = () => {
      if (pending !== detach) return
      pending = null
      for (const run of detaches) run()
    }
    pending = detach
    return detach
  }
}
