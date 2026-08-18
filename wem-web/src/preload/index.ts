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
  // daemon 连接钥匙（网页读不到磁盘文件，所以渲染进程只能经主进程转发拿）
  getDaemonToken: () => ipcRenderer.invoke('daemon:token'),
})
