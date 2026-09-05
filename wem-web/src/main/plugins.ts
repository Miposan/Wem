/**
 * Plugin discovery — Electron main 的插件扫描与分发
 *
 * 启动时扫描 ~/.wem/plugins/ 目录，读每个子目录的 plugin.json（含
 * pages/panels/settings 贡献点声明）经 IPC 送 renderer。renderer 只拿
 * manifest 就能渲染入口图标和设置表单；点击入口时再经 plugins:getCode
 * 按需取入口代码（代码零执行就有入口，按需加载）。
 *
 * 热加载：fs.watch 监听目录变化，变化后重新送 manifest 列表，renderer
 * 自行比对新旧（卸载移除入口、更新后重新加载）。
 *
 * 插件数据目录：userData/plugin-data/<name>/，经 plugins:fs:* IPC 读写，
 * 路径拼进专属目录前先解析，逃逸专属目录的路径直接报错。
 */

import { app, ipcMain, BrowserWindow } from 'electron'
import {
  readdirSync, readFileSync, writeFileSync, existsSync, rmSync, mkdirSync, watch,
  statSync, type FSWatcher,
} from 'fs'
import { join, resolve, sep } from 'path'

function getMainWindow(): Electron.BrowserWindow | null {
  const wins = BrowserWindow.getAllWindows()
  return wins[0] ?? null
}

/** 插件目录（全局级；项目级 .wem/plugins/ 后续加） */
function pluginsDir(): string {
  return join(app.getPath('home'), '.wem', 'plugins')
}

// ─── Manifest 扫描 ─────────────────────────────────────────────

/** plugin.json 的形状（与 renderer 的 PluginManifest 同构，main 侧不做校验只透传） */
export interface PluginManifestData {
  name: string
  version: string
  title: string
  description?: string
  entry?: string
  panels?: Array<{ id: string; title: string; icon?: string }>
  pages?: Array<{ id: string; title: string; icon?: string }>
  settings?: Array<Record<string, unknown>>
}

/** 扫描全部插件目录，返回 manifest 列表（不含入口代码） */
export function scanPluginManifests(): PluginManifestData[] {
  const dir = pluginsDir()
  if (!existsSync(dir)) return []

  const results: PluginManifestData[] = []
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (!entry.isDirectory()) continue
    const manifestPath = join(dir, entry.name, 'plugin.json')
    if (!existsSync(manifestPath)) continue
    try {
      results.push(JSON.parse(readFileSync(manifestPath, 'utf-8')))
    } catch (err) {
      console.error(`[plugins] ${entry.name}: plugin.json 解析失败`, err)
    }
  }
  return results
}

/** 按需读一个插件的入口 JS（renderer 点击入口时才调） */
function readPluginCode(pluginName: string): string {
  const manifest = readManifest(pluginName)
  const entryFile = manifest.entry ?? './index.js'
  const codePath = resolve(pluginsDir(), pluginName, entryFile)
  // 入口路径必须还在插件目录内（entry 字段写 ../../ 之类的逃逸拒绝）
  if (!codePath.startsWith(resolve(pluginsDir(), pluginName) + sep)) {
    throw new Error(`插件 ${pluginName} 的 entry 路径越界: ${entryFile}`)
  }
  if (!existsSync(codePath)) {
    throw new Error(`插件 ${pluginName} 入口代码不存在: ${codePath}`)
  }
  return readFileSync(codePath, 'utf-8')
}

function readManifest(pluginName: string): PluginManifestData {
  const manifestPath = join(pluginsDir(), pluginName, 'plugin.json')
  if (!existsSync(manifestPath)) {
    throw new Error(`插件 ${pluginName} 不存在`)
  }
  return JSON.parse(readFileSync(manifestPath, 'utf-8'))
}

// ─── IPC 注册 ──────────────────────────────────────────────────

/** 发送 manifest 列表到 renderer */
function sendManifestsToRenderer(): void {
  const win = getMainWindow()
  if (!win || win.isDestroyed()) return
  win.webContents.send('plugins:list', scanPluginManifests())
}

/** 初始化插件系统（main 窗口创建后调） */
export function initPlugins(): void {
  // manifest 列表（renderer 启动时主动拉 + 热加载推送）
  ipcMain.handle('plugins:getAll', () => scanPluginManifests())

  // 按需取入口代码（点击入口时才加载插件代码）
  ipcMain.handle('plugins:getCode', (_e, name: string) => readPluginCode(name))

  // 插件存储（KV，存 userData/plugin-storage/）
  ipcMain.handle('plugins:storage:get', (_e, key: string) => pluginStorageGet(key))
  ipcMain.handle('plugins:storage:set', (_e, key: string, value: string) => pluginStorageSet(key, value))
  ipcMain.handle('plugins:storage:remove', (_e, key: string) => pluginStorageRemove(key))

  // 插件数据目录（二进制大文件，限 userData/plugin-data/<name>/ 内）
  ipcMain.handle('plugins:fs:write', (_e, name: string, path: string, data: Uint8Array | string) =>
    pluginDataWrite(name, path, data))
  ipcMain.handle('plugins:fs:read', (_e, name: string, path: string) => pluginDataRead(name, path))
  ipcMain.handle('plugins:fs:readdir', (_e, name: string, path: string) => pluginDataReadDir(name, path))
  ipcMain.handle('plugins:fs:remove', (_e, name: string, path: string) => pluginDataRemove(name, path))
  ipcMain.handle('plugins:fs:exists', (_e, name: string, path: string) => pluginDataExists(name, path))

  // 启动时送一次
  sendManifestsToRenderer()

  // 热加载：监听目录变化
  const dir = pluginsDir()
  if (existsSync(dir)) {
    let debounceTimer: ReturnType<typeof setTimeout> | null = null
    const watcher: FSWatcher = watch(dir, { recursive: true }, () => {
      // 防抖：编辑器保存会触发多个事件
      if (debounceTimer) clearTimeout(debounceTimer)
      debounceTimer = setTimeout(() => {
        sendManifestsToRenderer()
      }, 500)
    })
    // 窗口关闭时停掉
    const win = getMainWindow()
    if (win) {
      win.on('closed', () => watcher.close())
    }
  }
}

// ─── 插件存储（KV）────────────────────────────────────────────

/** 存储文件路径：userData/plugin-storage/<安全化 key>.txt */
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

// ─── 插件数据目录（二进制文件）────────────────────────────────

/** 插件数据根：userData/plugin-data/<name>/ */
function pluginDataRoot(pluginName: string): string {
  // 插件名只允许字母数字连字符（目录名安全化）
  if (!/^[\w-]+$/.test(pluginName)) {
    throw new Error(`非法插件名: ${pluginName}`)
  }
  const root = resolve(join(app.getPath('userData'), 'plugin-data', pluginName))
  mkdirSync(root, { recursive: true })
  return root
}

/** 把插件给的相对路径解析进专属目录，越界拒绝 */
function resolveInRoot(root: string, path: string): string {
  const abs = resolve(join(root, path))
  if (!abs.startsWith(root + sep)) {
    throw new Error(`插件数据路径越界: ${path}`)
  }
  return abs
}

function pluginDataWrite(name: string, path: string, data: Uint8Array | string): void {
  const abs = resolveInRoot(pluginDataRoot(name), path)
  mkdirSync(join(abs, '..'), { recursive: true })
  writeFileSync(abs, data)
}

function pluginDataRead(name: string, path: string): Uint8Array {
  const abs = resolveInRoot(pluginDataRoot(name), path)
  return new Uint8Array(readFileSync(abs))
}

function pluginDataReadDir(name: string, path: string): Array<{ name: string; isDirectory: boolean }> {
  const abs = resolveInRoot(pluginDataRoot(name), path)
  return readdirSync(abs, { withFileTypes: true }).map((e) => ({
    name: e.name,
    isDirectory: e.isDirectory(),
  }))
}

function pluginDataRemove(name: string, path: string): void {
  const abs = resolveInRoot(pluginDataRoot(name), path)
  if (existsSync(abs)) rmSync(abs, { recursive: true })
}

function pluginDataExists(name: string, path: string): boolean {
  const abs = resolveInRoot(pluginDataRoot(name), path)
  return existsSync(abs) && statSync(abs).isFile()
}
