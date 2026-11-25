/**
 * spaceStore — 打开着的空间，和当前在哪一个里
 *
 * 空间是一个文件夹加它的 .wem，由 daemon 打开和关闭。这里存的是 daemon 列出来的那一份，
 * 不自己攒；「当前」是侧栏、命令面板这些地方默认操作的那个空间。
 *
 * 句柄只在一回 daemon 进程里有效，daemon 重启之后同一个文件夹会拿到另一个句柄，所以
 * 「上次用的」记的是文件夹的路径：daemon 重启后照着清单把空间再打开一遍，这里按路径找回去。
 *
 * 打开、关闭、列出失败都记在 error 里，由侧栏显示；动作本身不抛。
 */

import { create } from 'zustand'
import { persist } from 'zustand/middleware'
import { closeSpace, listSpaces, openSpace, SPACES_CHANGED } from '@/api/knowledge'
import { wsClient } from '@/api/ws'
import type { SpaceInfo } from '@/types/knowledge'

interface SpaceState {
  /** daemon 里打开着的全部空间，按路径排。还没列过是 null；列失败时保持上一次的。 */
  spaces: SpaceInfo[] | null
  /** 当前空间的句柄。一个都没打开是 null。 */
  current: string | null
  /** 上次用的空间的文件夹，记在 localStorage。 */
  lastRoot: string | null
  /** 最近一次失败的原因；成功之后清掉。 */
  error: string | null
}

interface SpaceActions {
  /** 面板挂载入口：订阅 spaces.changed，列一遍（幂等） */
  init(): Promise<void>
  /**
   * 重新列一遍。当前空间还开着就保持；不在了回到上次用的那个，再没有就用列表第一个，
   * 列表是空就是没有。
   */
  refresh(): Promise<void>
  /** 打开一个文件夹成为空间，并切到它。 */
  open(path: string): Promise<void>
  /** 不再打开一个空间。文件夹不动。 */
  close(space: string): Promise<void>
  /** 切到已经打开着的另一个空间。 */
  setCurrent(space: string): void
}

export type SpaceStore = SpaceState & SpaceActions

// init 每次面板挂载都调，订阅只能挂一次，否则一条通知会重列 N 遍
let subscribed = false

function describe(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

/** 列表里该当当前空间的那一个：先找原来的，再找上次用的，再没有就第一个。 */
function pickCurrent(spaces: SpaceInfo[], current: string | null, lastRoot: string | null): SpaceInfo | null {
  return (
    spaces.find((space) => space.id === current) ??
    spaces.find((space) => space.root === lastRoot) ??
    spaces[0] ??
    null
  )
}

export const useSpaceStore = create<SpaceStore>()(
  persist(
    (set, get) => ({
      spaces: null,
      current: null,
      lastRoot: null,
      error: null,

      async init() {
        if (!subscribed) {
          subscribed = true
          wsClient.onNotification(SPACES_CHANGED, () => void get().refresh())
        }
        await get().refresh()
      },

      async refresh() {
        // rpc 在 WS 未 OPEN 时立即拒绝：先等建连（main.tsx 的 connect 不等待）
        await wsClient.connect().catch(() => {})
        let spaces: SpaceInfo[]
        try {
          spaces = await listSpaces()
        } catch (error) {
          set({ error: `列出空间失败：${describe(error)}` })
          return
        }
        const next = pickCurrent(spaces, get().current, get().lastRoot)
        set({ spaces, current: next?.id ?? null, lastRoot: next?.root ?? null, error: null })
      },

      async open(path) {
        try {
          const space = await openSpace(path)
          set({ current: space.id, lastRoot: space.root, error: null })
        } catch (error) {
          set({ error: `打开 ${path} 失败：${describe(error)}` })
          return
        }
        await get().refresh()
      },

      async close(space) {
        try {
          await closeSpace(space)
        } catch (error) {
          set({ error: `关闭空间失败：${describe(error)}` })
          return
        }
        await get().refresh()
      },

      setCurrent(space) {
        const root = get().spaces?.find((candidate) => candidate.id === space)?.root ?? null
        set({ current: space, lastRoot: root })
      },
    }),
    {
      name: 'wem-space',
      // 只记上次用的是哪个文件夹；句柄和列表每次启动都重新问 daemon
      partialize: (state) => ({ lastRoot: state.lastRoot }),
    },
  ),
)
