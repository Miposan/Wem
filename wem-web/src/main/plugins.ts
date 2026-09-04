/**
 * Plugin discovery — Electron main 的插件扫描与分发
 *
 * 启动时扫描 ~/.wem/plugins/ 目录，读每个子目录的 plugin.json + 编译产物，
 * 经 IPC 送到 renderer（renderer 的 PluginHost 求值执行）。
 *
 * 热加载：fs.watch 监听目录变化，新插件送 renderer 加载，
 * 删除的插件通知 renderer 卸载。
 */

import { app, ipcMain, BrowserWindow } from 'electron'
import { readdirSync, readFileSync, existsSync, watch, type FSWatcher } from 'fs'
import { join } from 'path'

function getMainWindow(): Electron.BrowserWindow | null {
  const wins = BrowserWindow.getAllWindows()
  return wins[0] ?? null
}

/** 插件目录（全局级；项目级 .wem/plugins/ 后续加） */
function pluginsDir(): string {
  return join(app.getPath('home'), '.wem', 'plugins')
}

/** 插件数据（manifest + 编译产物代码），IPC 送 renderer 的形态 */
interface PluginPayload {
  manifest: PluginManifestData
  code: string
}

interface PluginManifestData {
  name: string
  version: string
  title: string
  description?: string
  entry?: string
}

/** 扫描全部插件目录，返回可加载的插件列表 */
function scanPlugins(): PluginPayload[] {
  const dir = pluginsDir()
  if (!existsSync(dir)) return []

  const results: PluginPayload[] = []
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (!entry.isDirectory()) continue
    const pluginDir = join(dir, entry.name)
    const manifestPath = join(pluginDir, 'plugin.json')
    if (!existsSync(manifestPath)) continue

    try {
      const manifest: PluginManifestData = JSON.parse(readFileSync(manifestPath, 'utf-8'))
      const entryFile = manifest.entry ?? './dist/index.js'
      const codePath = join(pluginDir, entryFile)
      if (!existsSync(codePath)) {
        console.warn(`[plugins] ${entry.name}: 编译产物不存在 (${codePath})，跳过`)
        continue
      }
      const code = readFileSync(codePath, 'utf-8')
      results.push({ manifest, code })
    } catch (err) {
      console.error(`[plugins] ${entry.name}: 读取失败`, err)
    }
  }
  return results
}

/** 发送插件列表到 renderer */
function sendPluginsToRenderer(): void {
  const win = getMainWindow()
  if (!win || win.isDestroyed()) return
  const plugins = scanPlugins()
  win.webContents.send('plugins:list', plugins)
}

/** 初始化插件系统（main 窗口创建后调） */
export function initPlugins(): void {
  // renderer 主动请求插件列表（重连或重载时）
  ipcMain.handle('plugins:getAll', () => {
    return scanPlugins()
  })

  // 插件存储（KV，存 userData/plugins/<name>.json）
  ipcMain.handle('plugins:storage:get', (_e, key: string) => {
    return pluginStorageGet(key)
  })
  ipcMain.handle('plugins:storage:set', (_e, key: string, value: string) => {
    return pluginStorageSet(key, value)
  })
  ipcMain.handle('plugins:storage:remove', (_e, key: string) => {
    return pluginStorageRemove(key)
  })

  // 启动时送一次
  sendPluginsToRenderer()

  // 热加载：监听目录变化
  const dir = pluginsDir()
  if (existsSync(dir)) {
    let debounceTimer: ReturnType<typeof setTimeout> | null = null
    const watcher: FSWatcher = watch(dir, { recursive: true }, () => {
      // 防抖：编辑器保存会触发多个事件
      if (debounceTimer) clearTimeout(debounceTimer)
      debounceTimer = setTimeout(() => {
        sendPluginsToRenderer()
      }, 500)
    })
    // 窗口关闭时停掉
    const win = getMainWindow()
    if (win) {
      win.on('closed', () => watcher.close())
    }
  }
}

// ─── 插件存储（Electron userData 下的 JSON 文件）─────────────

import { mkdirSync, writeFileSync, rmSync } from 'fs'

/** 存储文件路径：userData/plugins/storage/<hash>.json */
function storageDir(): string {
  const dir = join(app.getPath('userData'), 'plugin-storage')
  mkdirSync(dir, { recursive: true })
  return dir
}

/** key → 文件名（安全化：只留字母数字和连字符） */
function keyToFilename(key: string): string {
  return key.replace(/[^a-zA-Z0-9:-]/g, '_') + '.txt'
}

function pluginStorageGet(key: string): string | null {
  const path = join(storageDir(), keyToFilename(key))
  if (!existsSync(path)) return null
  return readFileSync(path, 'utf-8')
}

function pluginStorageSet(key: string, value: string): void {
  writeFileSync(join(storageDir(), keyToFilename(key)), value, 'utf-8')
}

function pluginStorageRemove(key: string): void {
  const path = join(storageDir(), keyToFilename(key))
  if (existsSync(path)) rmSync(path)
}
