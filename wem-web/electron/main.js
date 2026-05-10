import { app, BrowserWindow } from 'electron'
import { spawn } from 'child_process'
import path from 'path'
import { fileURLToPath } from 'url'

const __filename = fileURLToPath(import.meta.url)
const __dirname = path.dirname(__filename)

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
    },
  })

  const isDev = !app.isPackaged
  if (isDev) {
    mainWindow.loadURL('http://localhost:5173')
  } else {
    mainWindow.loadFile(path.resolve(__dirname, '../dist/index.html'))
  }
}

app.whenReady().then(() => {
  startBackend()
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
