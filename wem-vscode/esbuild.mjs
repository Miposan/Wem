// 扩展宿主打包（Node 目标；vscode 模块由宿主提供，保持 external）
import { build, context } from 'esbuild'

const watch = process.argv.includes('--watch')
const opts = {
  entryPoints: ['src/extension.ts'],
  bundle: true,
  outfile: 'out/extension.js',
  platform: 'node',
  format: 'cjs',
  target: 'node20',
  external: ['vscode'],
  sourcemap: true,
  logLevel: 'info',
}

if (watch) {
  const ctx = await context(opts)
  await ctx.watch()
} else {
  await build(opts)
}
