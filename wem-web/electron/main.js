import { app, BrowserWindow, ipcMain, dialog } from 'electron'
import { spawn } from 'child_process'
import path from 'path'
import fs from 'fs/promises'
import { fileURLToPath } from 'url'

const __filename = fileURLToPath(import.meta.url)
const __dirname = path.dirname(__filename)

const VITE_PORT = 5174
const BACKEND_PORT = 6809
let mainWindow = null
let backendProcess = null

function startBackend() {
  const isDev = !app.isPackaged
  const binaryName = process.platform === 'win32' ? 'wem-kernel.exe' : 'wem-kernel'

  const binaryPath = isDev
    ? path.resolve(__dirname, '../../wem-kernel/target/release', binaryName)
    : path.join(process.resourcesPath, 'backend', binaryName)

  backendProcess = spawn(binaryName, ['serve', '--port', String(BACKEND_PORT)], {
    cwd: path.dirname(binaryPath),
    stdio: 'pipe',
    env: { ...process.env, RUST_LOG: 'info' },
  })

  backendProcess.stdout?.on('data', (data) => console.log(`[backend] ${data}`))
  backendProcess.stderr?.on('data', (data) => console.log(`[backend] ${data}`))
  backendProcess.on('exit', (code) => console.log(`[backend] exited with code ${code}`))
}

function createWindow() {
  mainWindow = new BrowserWindow({
    width: 1200,
    height: 800,
    minWidth: 800,
    minHeight: 600,
    titleBarStyle: 'hiddenInset',
    backgroundColor: '#ffffff',
    webPreferences: {
      contextIsolation: true,
      preload: path.resolve(__dirname, 'preload.cjs'),
    },
  })

  const isDev = !app.isPackaged
  if (isDev) {
    mainWindow.loadURL(`http://localhost:${VITE_PORT}`)
  } else {
    mainWindow.loadFile(path.resolve(__dirname, '../dist/index.html'))
  }
}

app.whenReady().then(() => {
  startBackend()

  ipcMain.handle('dialog:openDirectory', async () => {
    const result = await dialog.showOpenDialog(mainWindow, {
      properties: ['openDirectory'],
    })
    return result.filePaths[0] || null
  })

  ipcMain.handle('fs:readdir', async (_event, dirPath) => {
    const entries = await fs.readdir(dirPath, { withFileTypes: true })
    const result = []
    for (const entry of entries) {
      if (entry.name.startsWith('.')) continue
      result.push({
        name: entry.name,
        path: path.join(dirPath, entry.name),
        isDirectory: entry.isDirectory(),
        isFile: entry.isFile(),
      })
    }
    result.sort((a, b) => {
      if (a.isDirectory !== b.isDirectory) return a.isDirectory ? -1 : 1
      return a.name.localeCompare(b.name)
    })
    return result
  })

  ipcMain.handle('fs:readFile', async (_event, filePath) => {
    const stat = await fs.stat(filePath)
    if (stat.size > 10 * 1024 * 1024) throw new Error('File too large (>10MB)')
    return fs.readFile(filePath, 'utf-8')
  })

  ipcMain.handle('fs:stat', async (_event, filePath) => {
    const stat = await fs.stat(filePath)
    return {
      size: stat.size,
      isFile: stat.isFile(),
      isDirectory: stat.isDirectory(),
      mtime: stat.mtime.toISOString(),
    }
  })

  setTimeout(createWindow, 1000)

  app.on('activate', () => {
    if (BrowserWindow.getAllWindows().length === 0) createWindow()
  })
})

app.on('window-all-closed', () => {
  if (backendProcess) backendProcess.kill()
  if (process.platform !== 'darwin') app.quit()
})

app.on('before-quit', () => {
  if (backendProcess) backendProcess.kill()
})
