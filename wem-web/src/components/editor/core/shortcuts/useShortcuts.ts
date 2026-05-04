import { useSyncExternalStore } from 'react'
import * as R from './registry'
import type { ShortcutDef, ShortcutBinding } from './types'

type Snapshot = (ShortcutDef & { binding: ShortcutBinding })[]

let cached: Snapshot | null = null

function subscribe(listener: () => void): () => void {
  return R.subscribe(() => {
    cached = null
    listener()
  })
}

function getSnapshot(): Snapshot {
  if (!cached) cached = R.getAll()
  return cached
}

export function useShortcuts() {
  const all = useSyncExternalStore(subscribe, getSnapshot)
  return { all }
}
