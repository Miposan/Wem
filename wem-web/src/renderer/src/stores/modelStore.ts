/**
 * modelStore — daemon 模型路由表快照（agent.model.list）
 *
 * 独立成店的原因：模型列表是 daemon 配置级信息，助手对话与文件夹对话
 * 两个 store 都要消费——谁持有都会造成不必要的互相依赖。快照语义：
 * 设置界面保存配置后热重载，需手动 refresh。
 */
import { create } from 'zustand'
import { wsClient } from '@/api/ws'
import { listModels } from '@/api/agent'

interface ModelStore {
  models: string[]
  /** 新会话的默认模型（models[0]；daemon 侧 default_model 路由兜底） */
  defaultModel: string
  /** 拉取模型列表（幂等：已拉过不重复拉；失败不置位，下次挂载重试） */
  init(): Promise<void>
  /** 强制刷新（设置界面保存配置后调用） */
  refresh(): Promise<void>
}

let loaded = false

export const useModelStore = create<ModelStore>((set) => ({
  models: [],
  defaultModel: '',

  async init() {
    if (loaded) return
    // rpc 在 WS 未 OPEN 时立即拒绝：先等建连（main.tsx 的 connect 不等待）
    await wsClient.connect().catch(() => {})
    const models = await listModels().catch(() => null)
    if (models === null) return
    loaded = true
    set({ models, defaultModel: models[0] ?? '' })
  },

  async refresh() {
    await wsClient.connect().catch(() => {})
    const models = await listModels().catch(() => [] as string[])
    set({ models, defaultModel: models[0] ?? '' })
  },
}))
