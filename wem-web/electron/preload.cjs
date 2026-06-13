const { contextBridge, ipcRenderer } = require('electron')

contextBridge.exposeInMainWorld('electronFS', {
  readdir: (dirPath) => ipcRenderer.invoke('fs:readdir', dirPath),
  readFile: (filePath) => ipcRenderer.invoke('fs:readFile', filePath),
  stat: (filePath) => ipcRenderer.invoke('fs:stat', filePath),
  showOpenDialog: () => ipcRenderer.invoke('dialog:openDirectory'),
})
