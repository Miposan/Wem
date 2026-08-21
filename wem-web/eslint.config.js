import js from '@eslint/js'
import globals from 'globals'
import reactHooks from 'eslint-plugin-react-hooks'
import reactRefresh from 'eslint-plugin-react-refresh'
import tseslint from 'typescript-eslint'
import { defineConfig, globalIgnores } from 'eslint/config'

export default defineConfig([
  // dist（vite 产物）与 out（electron-builder 产物）都是构建输出，不参与 lint
  globalIgnores(['dist', 'out']),
  {
    files: ['**/*.{ts,tsx}'],
    extends: [
      js.configs.recommended,
      tseslint.configs.recommended,
      reactHooks.configs.flat.recommended,
      reactRefresh.configs.vite,
    ],
    languageOptions: {
      ecmaVersion: 2020,
      globals: globals.browser,
    },
    rules: {
      // editor 块组件经 textBlockEditableProps 在 render 中传递 ref（既有
      // 设计：DOM ref 交给 contenteditable 管线），React Compiler 的这条
      // 新规则对其误报——组件不读 ref.current，只做传递
      'react-hooks/refs': 'off',
      // context + useContext hook 同文件是 React 官方文档模式
      // （EditorSettings / SlashMenuContext / theme 等）；按钮导出 variants
      // 供 cva 复用也是 shadcn 标准形态。fast-refresh 热更粒度损失可接受
      'react-refresh/only-export-components': 'off',
    },
  },
])
