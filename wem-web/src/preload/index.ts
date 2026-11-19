/**
 * Preload — contextBridge 安全桥
 *
 * contextIsolation 下 renderer 无 Node 权限；此处仅暴露白名单 IPC。
 * renderer 通过 window.electronFS 调用，背后 ipcRenderer.invoke 到 main。
 * 业务通信（agent / Loro 同步）不走这里，renderer 直连 daemon。
 */

import { contextBridge, ipcRenderer } from 'electron'

contextBridge.exposeInMainWorld('electronFS', {
  readdir: (dirPath: string) => ipcRenderer.invoke('fs:readdir', dirPath),
  readFile: (filePath: string) => ipcRenderer.invoke('fs:readFile', filePath),
  stat: (filePath: string) => ipcRenderer.invoke('fs:stat', filePath),
  showOpenDialog: () => ipcRenderer.invoke('dialog:openDirectory'),
  // 插件系统（PluginHost 的 storage 经此读写）
  pluginStorageGet: (key: string) => ipcRenderer.invoke('plugins:storage:get', key),
  pluginStorageSet: (key: string, value: string) => ipcRenderer.invoke('plugins:storage:set', key, value),
  pluginStorageRemove: (key: string) => ipcRenderer.invoke('plugins:storage:remove', key),
  // 插件 manifest 列表（renderer 启动时主动拉，只含声明不含代码）
  getPlugins: () => ipcRenderer.invoke('plugins:getAll'),
  // 热加载推送（~/.wem/plugins/ 目录变化时 main 重扫后推送）
  onPluginList: (cb: (manifests: unknown[]) => void) => {
    const handler = (_e: unknown, manifests: unknown[]) => cb(manifests)
    ipcRenderer.on('plugins:list', handler)
    return () => ipcRenderer.removeListener('plugins:list', handler)
  },
  // 按需取入口代码（点击入口时才加载插件代码）
  getPluginCode: (name: string) => ipcRenderer.invoke('plugins:getCode', name),
  // 插件数据目录（二进制大文件；路径限插件专属目录内，main 侧校验越界）
  pluginFsWrite: (name: string, path: string, data: Uint8Array | string) =>
    ipcRenderer.invoke('plugins:fs:write', name, path, data),
  pluginFsRead: (name: string, path: string) => ipcRenderer.invoke('plugins:fs:read', name, path),
  pluginFsReadDir: (name: string, path: string) => ipcRenderer.invoke('plugins:fs:readdir', name, path),
  pluginFsRemove: (name: string, path: string) => ipcRenderer.invoke('plugins:fs:remove', name, path),
  pluginFsExists: (name: string, path: string) => ipcRenderer.invoke('plugins:fs:exists', name, path),
})

// daemon 端口：唯一的决定者是主进程（它决定拉起哪个构建的 daemon，也负责给 WS
// 握手补 Origin）。renderer 跟随它，构建期不再烘死第二份端口事实。
// 同步 IPC 是为了在页面脚本之前拿到常量——异步会让 ws 单例要等一个 Promise。
contextBridge.exposeInMainWorld('wemDaemonPort', ipcRenderer.sendSync('daemon:port') as number)
