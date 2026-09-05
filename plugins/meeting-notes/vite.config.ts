/**
 * 构建配置：TS + React 源码打成单文件 IIFE 产物。
 *
 * 产物形态约定：dist/index.js 一个文件（无代码分割——宿主用 new Function
 * 求值，不支持 import）。import type 宿主类型在构建期擦除，运行时零依赖。
 */
import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import { resolve } from 'path'

export default defineConfig({
  plugins: [react()],
  resolve: {
    alias: {
      '@wem': resolve(__dirname, '../../wem-web/src/renderer/src'),
    },
  },
  build: {
    lib: {
      entry: resolve(__dirname, 'src/index.tsx'),
      name: 'MeetingNotesPlugin',
      formats: ['iife'],
      fileName: () => 'index.js',
    },
    outDir: 'dist',
    emptyOutDir: true,
    minify: false,
  },
})
