# plugins — 桌面端插件源码

每个子目录是一个插件，受 git 管理。安装目录是 ~/.wem/plugins/，开发时用
junction 链接过去（Windows 免管理员权限）：

    powershell -Command "New-Item -ItemType Junction -Path \"$env:USERPROFILE\.wem\plugins\<name>\" -Target \"L:\CCSpace\Wem\plugins\<name>\""

## 插件形态（两种）

**工程化插件**（真实功能的标准形态，如 meeting-notes）：

    <name>/
      plugin.json        manifest + 贡献点声明，entry 指向 ./dist/index.js
      package.json       独立包（react / vite / typescript）
      tsconfig.json      paths 别名 @wem/* → wem-web/src/renderer/src（类型契约）
      vite.config.ts     IIFE 单文件产物（CSS 经 ?inline 内联，宿主只求值一个文件）
      src/
        index.tsx        入口：__wemPlugin 注册 activate
        context.ts       类型桥（import type 宿主 PluginContext，构建期擦除）
        …                组件、管线、样式按职责拆文件

构建：cd plugins/<name> && npm install && npm run build（watch 模式 npm run watch）。
junction 链接后构建产物直接生效，宿主 fs.watch 热加载，无需拷贝。

**无构建插件**（验证级，如 hello-world）：直接 index.js（IIFE），源码即产物，
仅适合几十行的演示，正式功能一律用工程化形态。

## 贡献点声明（宿主零执行渲染，点击才加载）

- pages: 主区域完整页面（tab 挂载点，如会议纪要）
- panels: 侧边栏窄面板
- settings: 设置表单声明，宿主统一渲染，值存插件 KV（key 约定 settings:<key>）

## 插件可用的 API 面（PluginContext，类型见 wem-web plugins/types.ts）

- registerPage / registerPanel / registerCommand（全部返回 Disposable）
- ctx.ui.openPage(id)
- ctx.storage（KV）/ ctx.fs（专属数据目录 userData/plugin-data/<name>/，二进制大文件）
- ctx.rpc（daemon 全量 RPC）/ ctx.on（宿主事件：agent:event 等）

## 原则

- 数据自持：插件的数据（设置、业务数据、音频等）由插件自己维护
  （storage + fs），不写知识库；需要跨端共享时再议。
- 主题跟随：插件 UI 的颜色走宿主 CSS 变量（--background 等），
  不自带配色。
- 构建产物（dist/、node_modules/）不进 git。
