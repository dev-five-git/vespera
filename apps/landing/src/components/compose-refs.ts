import type { Ref } from 'react'

// Joins a caller's ref with a component's own ref so that neither replaces the
// other. Every ref receives the node on attach. A callback ref that returns a
// cleanup stops React from calling it with null on detach, so the composed
// cleanup forwards the detach to each ref: to its cleanup, or to ref(null) when
// it has none (what React would have done).
export function composeRefs<T>(
  ...refs: (Ref<T> | undefined)[]
): (node: T | null) => () => void {
  return (node) => {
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
    return () => {
      for (const detach of detaches) detach()
    }
  }
}
