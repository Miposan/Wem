/**
 * projectStore — 当前工作空间（本地目录）
 *
 * 「工作空间」= 本地项目目录，是 agent 的工作根（读文件 / 执行命令 /
 * apply_patch 的基础路径 + 权限安全边界）、左侧文件树视图的根。
 *
 * 与 `workspaceStore`（dock 停靠布局）是两个概念：那个管「面板怎么摆」，
 * 这个管「当前在哪个项目目录里工作」。
 *
 * 选中目录来自 Electron `dialog:openDirectory`（见 api/fs.ts showOpenDialog），
 * 通过 IPC 由 main 进程弹出系统目录选择框，renderer 只拿回路径字符串。
 */

import { create } from 'zustand'
import { persist } from 'zustand/middleware'

interface ProjectState {
  /** 当前工作空间目录的绝对路径（null = 尚未选择） */
  dir: string | null
}

interface ProjectActions {
  setDir: (dir: string | null) => void
}

export type ProjectStore = ProjectState & ProjectActions

export const useProjectStore = create<ProjectStore>()(
  persist(
    (set) => ({
      dir: null,

      setDir: (dir) => set({ dir }),
    }),
    {
      name: 'wem-project',
      // 仅持久化数据字段，actions 不写入
      partialize: (s) => ({ dir: s.dir }),
    },
  ),
)
