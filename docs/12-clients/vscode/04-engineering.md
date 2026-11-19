# VSCode 插件工程

## 工程边界

`wem-vscode` 是独立 npm 工程：

```text
wem-vscode/
  src/
    extension.ts        # 扩展入口与命令
    daemon.ts           # 探测、拉起、重启 daemon
    rpc.ts              # 扩展宿主的 daemon WebSocket 客户端
    editor/             # 上下文采集与 IPC server
    host/               # webview provider 与 HTML
    webview-ui/         # 独立 React UI、类型、API、状态归约
  out/
    extension.js        # esbuild 产出的扩展宿主代码
    webview/            # Vite 产出的 webview 代码
```

它不通过 Vite alias、TypeScript path 或相对路径引用 `wem-web`。依赖规则只有一条：

```text
wem-vscode → daemon 协议 → wem daemon
wem-vscode 不依赖 wem-web
```

两个前端可以使用同名 RPC 方法，也可以实现相似的状态机，但源码和构建图必须分离。协议是服务边界，前端库不是共享边界。

## 构建

```bat
cd /d L:\CCSpace\Wem\wem-vscode
npm run check
npm run build
```

扩展宿主代码由 esbuild 打包为 CommonJS；webview 由 Vite 打包，入口是 `src/webview-ui/main.tsx`。产物只保留 `extension.js`、`main.js`、`main.css` 和 Codicons 字体 `main.ttf`。

开发时按两步验证：

1. `npm run check` 验证类型；
2. `npm run build` 验证扩展宿主和 webview 都能打包。

## daemon 探测

扩展宿主按顺序解析可执行文件：

1. 用户设置 `wem.daemonPath`；
2. 开发目录 `../wem-rs/target/debug/wem.exe`；
3. PATH。

已有 daemon 直接复用；没有则启动 `wem daemon --host 127.0.0.1 --port <port>`。端口不是写死的，取 `daemon.ts` 的 `resolveDaemonPort`：`WEM_PORT` 覆盖一切，其次 `WEM_ENV`（dev/prod），都没设就按扩展的运行方式——`ExtensionMode.Development`（F5 加载源码，拉的是 `target/debug` 的 debug 构建）用开发端口 6810，正式安装用生产端口 6809，与 `wem-protocol/src/config.rs` 的 `default_port()` 同源。命令没有 `--managed` 参数，daemon 的退休机制是默认行为。

## 安全

1. webview CSP 禁止外连，脚本使用 nonce；
2. webview RPC 前缀走宿主白名单；
3. daemon 只监听回环地址并校验 WebSocket Origin；
4. IDE IPC server 只读，不执行副作用；
5. 审批界面只提供一次性允许和拒绝。

## 版本与状态

当前健康检查会读取 daemon 版本并写入输出日志。发布前还需要把它与本插件的预期版本对比：版本不一致提示重启 daemon，协议不兼容时拒绝继续调用。

webview 挂载后发送 `ready`，宿主补发当前连接状态和工作区。这个握手是有限的：状态未到时每 400ms 请求一次，最多 20 次，避免加载竞态导致双方互相等待。

## 发布

v0.1 以 VSIX 为交付形态：

```text
npm run build
vsce package
```

包内只留 `out/` 和 `media/`。`.vscodeignore`、README 与 LICENSE 还没补，现在的 `vsce package` 会把 `src/` 这类开发文件一并打进去。市场发布、自动更新和图标品牌化放在后续版本。
