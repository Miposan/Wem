/**
 * workspaceStore — 打开着的工作空间，和当前在哪一个里
 *
 * 工作空间是一个文件夹加它的 .wem，由 daemon 打开和关闭。这里存的是 daemon 列出来的那一份，
 * 不自己攒；「当前」是侧栏、命令面板这些地方默认操作的那个工作空间。
 *
 * 句柄只在一回 daemon 进程里有效，daemon 重启之后同一个文件夹会拿到另一个句柄，所以
 * 「上次用的」记的是文件夹的路径：daemon 重启后照着清单把工作空间再打开一遍，这里按路径找回去。
 *
 * 打开、关闭、列出失败都记在 error 里，由侧栏显示；动作本身不抛。
 */

import { create } from 'zustand'
import { persist } from 'zustand/middleware'
import {
  closeWorkspace,
  initWorkspace,
  listWorkspaces,
  openWorkspace,
  WORKSPACES_CHANGED,
} from '@/api/knowledge'
import { wsClient } from '@/api/ws'
import type { WorkspaceInfo } from '@/types/knowledge'

interface WorkspaceState {
  /** daemon 里打开着的全部工作空间，按路径排。还没列过是 null；列失败时保持上一次的。 */
  workspaces: WorkspaceInfo[] | null
  /** 当前工作空间的句柄。一个都没打开是 null。 */
  current: string | null
  /** 上次用的工作空间的文件夹，记在 localStorage。 */
  lastRoot: string | null
  /** 最近一次失败的原因；成功之后清掉。 */
  error: string | null
}

interface WorkspaceActions {
  /** 面板挂载入口：订阅 workspaces.changed，列一遍（幂等） */
  init(): Promise<void>
  /**
   * 重新列一遍。当前工作空间还开着就保持；不在了回到上次用的那个，再没有就用列表第一个，
   * 列表是空就是没有。
   */
  refresh(): Promise<void>
  /** 打开一个文件夹成为工作空间，并切到它。 */
  open(path: string): Promise<void>
  /** 在一个文件夹里初始化工作空间，并切到它。 */
  initialize(path: string): Promise<void>
  /** 不再打开一个工作空间。文件夹不动。 */
  close(workspace: string): Promise<void>
  /** 切到已经打开着的另一个工作空间。 */
  setCurrent(workspace: string): void
}

export type WorkspaceStore = WorkspaceState & WorkspaceActions

// init 每次面板挂载都调，订阅只能挂一次，否则一条通知会重列 N 遍
let subscribed = false

function describe(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

/** 列表里该当当前工作空间的那一个：先找原来的，再找上次用的，再没有就第一个。 */
function pickCurrent(workspaces: WorkspaceInfo[], current: string | null, lastRoot: string | null): WorkspaceInfo | null {
  return (
    workspaces.find((workspace) => workspace.id === current) ??
    workspaces.find((workspace) => workspace.root === lastRoot) ??
    workspaces[0] ??
    null
  )
}

export const useWorkspaceStore = create<WorkspaceStore>()(
  persist(
    (set, get) => ({
      workspaces: null,
      current: null,
      lastRoot: null,
      error: null,

      async init() {
        if (!subscribed) {
          subscribed = true
          wsClient.onNotification(WORKSPACES_CHANGED, () => void get().refresh())
        }
        await get().refresh()
      },

      async refresh() {
        // rpc 在 WS 未 OPEN 时立即拒绝：先等建连（main.tsx 的 connect 不等待）
        await wsClient.connect().catch(() => {})
        let workspaces: WorkspaceInfo[]
        try {
          workspaces = await listWorkspaces()
        } catch (error) {
          set({ error: `列出工作空间失败：${describe(error)}` })
          return
        }
        const next = pickCurrent(workspaces, get().current, get().lastRoot)
        set({ workspaces, current: next?.id ?? null, lastRoot: next?.root ?? null, error: null })
      },

      async open(path) {
        try {
          const workspace = await openWorkspace(path)
          set({ current: workspace.id, lastRoot: workspace.root, error: null })
        } catch (error) {
          set({ error: `打开 ${path} 失败：${describe(error)}` })
          return
        }
        await get().refresh()
      },

      async close(workspace) {
        try {
          await closeWorkspace(workspace)
        } catch (error) {
          set({ error: `关闭工作空间失败：${describe(error)}` })
          return
        }
        await get().refresh()
      },

      async initialize(path) {
        try {
          const workspace = await initWorkspace(path)
          set({ current: workspace.id, lastRoot: workspace.root, error: null })
        } catch (error) {
          set({ error: `初始化 ${path} 失败：${describe(error)}` })
          return
        }
        await get().refresh()
      },

      setCurrent(workspace) {
        const root = get().workspaces?.find((candidate) => candidate.id === workspace)?.root ?? null
        set({ current: workspace, lastRoot: root })
      },
    }),
    {
      name: 'wem-workspace',
      // 只记上次用的是哪个文件夹；句柄和列表每次启动都重新问 daemon
      partialize: (state) => ({ lastRoot: state.lastRoot }),
    },
  ),
)
