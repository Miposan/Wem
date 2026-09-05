/**
 * fs — Electron 文件系统 API 封装
 *
 * 通过 window.electronFS（由 preload 暴露）访问本地文件系统。
 * 非 Electron 环境下所有方法抛出错误。
 */

export interface DirEntry {
  name: string
  path: string
  isDirectory: boolean
  isFile: boolean
}

export interface FileStat {
  size: number
  isFile: boolean
  isDirectory: boolean
  mtime: string
}

declare global {
  interface Window {
    electronFS?: {
      readdir(dirPath: string): Promise<DirEntry[]>
      readFile(filePath: string): Promise<string>
      stat(filePath: string): Promise<FileStat>
      showOpenDialog(): Promise<string | null>
      /** daemon 连接钥匙（经主进程读本地文件；非 Electron 环境没有） */
      getDaemonToken(): Promise<string>
      // ── 插件系统（preload 暴露；非 Electron 环境没有）──
      pluginStorageGet(key: string): Promise<string | null>
      pluginStorageSet(key: string, value: string): Promise<void>
      pluginStorageRemove(key: string): Promise<void>
      getPlugins(): Promise<PluginManifestData[] | undefined>
      onPluginList(cb: (manifests: PluginManifestData[]) => void): () => void
      getPluginCode(name: string): Promise<string>
      pluginFsWrite(name: string, path: string, data: Uint8Array | string): Promise<void>
      pluginFsRead(name: string, path: string): Promise<Uint8Array>
      pluginFsReadDir(name: string, path: string): Promise<Array<{ name: string; isDirectory: boolean }>>
      pluginFsRemove(name: string, path: string): Promise<void>
      pluginFsExists(name: string, path: string): Promise<boolean>
    }
  }
}

/** IPC 送来的插件 manifest 形态（与 plugins/types.ts 的 PluginManifest 同构） */
interface PluginManifestData {
  name: string
  version: string
  title: string
  description?: string
  entry?: string
  panels?: Array<{ id: string; title: string; icon?: string }>
  pages?: Array<{ id: string; title: string; icon?: string }>
  settings?: Array<{
    key: string
    label: string
    type: 'string' | 'password' | 'number' | 'boolean' | 'select'
    default?: string | number | boolean
    options?: Array<{ label: string; value: string }>
    placeholder?: string
  }>
}

export function isElectron(): boolean {
  return !!window.electronFS
}

function fs() {
  if (!window.electronFS) throw new Error('Electron FS not available')
  return window.electronFS
}

export function readDir(dirPath: string): Promise<DirEntry[]> {
  return fs().readdir(dirPath)
}

export function readFileContent(filePath: string): Promise<string> {
  return fs().readFile(filePath)
}

export function statFile(filePath: string): Promise<FileStat> {
  return fs().stat(filePath)
}

export function showOpenDialog(): Promise<string | null> {
  return fs().showOpenDialog()
}

// ─── 语言检测 ──────────────────────────────────────────────────

const EXT_MAP: Record<string, string> = {
  ts: 'typescript', tsx: 'typescript',
  js: 'javascript', jsx: 'javascript', mjs: 'javascript',
  json: 'json',
  md: 'markdown', mdx: 'markdown',
  html: 'html', htm: 'html',
  css: 'css', scss: 'scss', less: 'less',
  py: 'python',
  rs: 'rust',
  go: 'go',
  java: 'java',
  sql: 'sql',
  yaml: 'yaml', yml: 'yaml',
  xml: 'xml',
  toml: 'ini',
  sh: 'shell', bash: 'shell',
  dockerfile: 'dockerfile',
  makefile: 'makefile',
  lua: 'lua',
  c: 'c', h: 'c',
  cpp: 'cpp', cc: 'cpp', cxx: 'cpp', hpp: 'cpp',
  rb: 'ruby',
  php: 'php',
  swift: 'swift',
  kt: 'kotlin',
  scala: 'scala',
  r: 'r',
}

export function languageFromPath(filePath: string): string {
  const name = filePath.split(/[\\/]/).pop() ?? ''
  const lower = name.toLowerCase()
  if (lower === 'dockerfile') return 'dockerfile'
  if (lower === 'makefile') return 'makefile'
  const ext = lower.split('.').pop() ?? ''
  return EXT_MAP[ext] ?? 'plaintext'
}

const BINARY_EXTS = new Set([
  'png', 'jpg', 'jpeg', 'gif', 'bmp', 'ico', 'svg', 'webp',
  'mp3', 'mp4', 'wav', 'avi', 'mov', 'mkv', 'flac', 'ogg',
  'zip', 'tar', 'gz', 'bz2', 'xz', '7z', 'rar',
  'pdf', 'doc', 'docx', 'xls', 'xlsx', 'ppt', 'pptx',
  'exe', 'dll', 'so', 'dylib', 'bin', 'dat',
  'woff', 'woff2', 'ttf', 'otf', 'eot',
])

export function isBinaryPath(filePath: string): boolean {
  const ext = filePath.split('.').pop()?.toLowerCase() ?? ''
  return BINARY_EXTS.has(ext)
}
