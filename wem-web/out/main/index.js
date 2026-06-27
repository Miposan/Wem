import { app, BrowserWindow, ipcMain, dialog } from "electron";
import { spawn } from "node:child_process";
import path from "node:path";
import fs from "node:fs/promises";
import { fileURLToPath } from "node:url";
import __cjs_mod__ from "node:module";
const __filename = import.meta.filename;
const __dirname = import.meta.dirname;
const require2 = __cjs_mod__.createRequire(import.meta.url);
const __dirname$1 = path.dirname(fileURLToPath(import.meta.url));
const RENDERER_URL = process.env["ELECTRON_RENDERER_URL"];
const BACKEND_HOST = "127.0.0.1";
const BACKEND_PORT = 6809;
const BACKEND_ORIGIN = `http://${BACKEND_HOST}:${BACKEND_PORT}`;
let mainWindow = null;
let backendProcess = null;
let spawnedBackend = false;
async function isBackendAlive() {
  try {
    const res = await fetch(`${BACKEND_ORIGIN}/api/v1/health`);
    return res.ok;
  } catch {
    return false;
  }
}
function resolveBackendBinary() {
  const binaryName = process.platform === "win32" ? "wem-kernel.exe" : "wem-kernel";
  if (app.isPackaged) {
    const p = path.join(process.resourcesPath, "backend", binaryName);
    return { path: p, cwd: path.dirname(p) };
  }
  const devPath = path.resolve(app.getAppPath(), "../../wem-kernel/target/release", binaryName);
  return { path: devPath, cwd: path.dirname(devPath) };
}
async function ensureBackend() {
  if (await isBackendAlive()) {
    console.log("[backend] 检测到已运行的 daemon，复用");
    return;
  }
  const resolved = resolveBackendBinary();
  if (!resolved) return;
  backendProcess = spawn(
    resolved.path,
    ["serve", "--host", BACKEND_HOST, "--port", String(BACKEND_PORT)],
    { cwd: resolved.cwd, stdio: ["ignore", "pipe", "pipe"], env: { ...process.env, RUST_LOG: "info" } }
  );
  spawnedBackend = true;
  backendProcess.stdout?.on("data", (d) => process.stdout.write(`[backend] ${d}`));
  backendProcess.stderr?.on("data", (d) => process.stderr.write(`[backend] ${d}`));
  backendProcess.on("exit", (code) => console.log(`[backend] exited with code ${code}`));
  for (let i = 0; i < 50; i++) {
    await new Promise((r) => setTimeout(r, 200));
    if (await isBackendAlive()) {
      console.log("[backend] daemon 就绪");
      return;
    }
  }
  console.error("[backend] daemon 启动超时");
}
function killBackend() {
  if (spawnedBackend && backendProcess) {
    backendProcess.kill();
    backendProcess = null;
  }
}
function createWindow() {
  mainWindow = new BrowserWindow({
    width: 1280,
    height: 832,
    minWidth: 800,
    minHeight: 600,
    titleBarStyle: "hiddenInset",
    backgroundColor: "#ffffff",
    show: false,
    webPreferences: {
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: false,
      // ESM preload 需要（contextIsolation 仍隔离）
      preload: path.join(__dirname$1, "../preload/index.mjs")
    }
  });
  mainWindow.on("ready-to-show", () => mainWindow?.show());
  mainWindow.on("closed", () => {
    mainWindow = null;
  });
  if (RENDERER_URL) {
    mainWindow.loadURL(RENDERER_URL);
  } else {
    mainWindow.loadFile(path.join(__dirname$1, "../renderer/index.html"));
  }
}
function registerIpc() {
  ipcMain.handle("dialog:openDirectory", async () => {
    const result = await dialog.showOpenDialog({ properties: ["openDirectory"] });
    return result.filePaths[0] ?? null;
  });
  ipcMain.handle("fs:readdir", async (_e, dirPath) => {
    const entries = await fs.readdir(dirPath, { withFileTypes: true });
    const result = [];
    for (const entry of entries) {
      if (entry.name.startsWith(".")) continue;
      result.push({
        name: entry.name,
        path: path.join(dirPath, entry.name),
        isDirectory: entry.isDirectory(),
        isFile: entry.isFile()
      });
    }
    result.sort(
      (a, b) => a.isDirectory !== b.isDirectory ? a.isDirectory ? -1 : 1 : a.name.localeCompare(b.name)
    );
    return result;
  });
  ipcMain.handle("fs:readFile", async (_e, filePath) => {
    const stat = await fs.stat(filePath);
    if (stat.size > 10 * 1024 * 1024) throw new Error("File too large (>10MB)");
    return fs.readFile(filePath, "utf-8");
  });
  ipcMain.handle("fs:stat", async (_e, filePath) => {
    const stat = await fs.stat(filePath);
    return {
      size: stat.size,
      isFile: stat.isFile(),
      isDirectory: stat.isDirectory(),
      mtime: stat.mtime.toISOString()
    };
  });
}
app.whenReady().then(async () => {
  await ensureBackend();
  registerIpc();
  createWindow();
  app.on("activate", () => {
    if (BrowserWindow.getAllWindows().length === 0) createWindow();
  });
});
app.on("window-all-closed", () => {
  killBackend();
  if (process.platform !== "darwin") app.quit();
});
app.on("before-quit", killBackend);
