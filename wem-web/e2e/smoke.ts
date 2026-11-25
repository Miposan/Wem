/**
 * 冒烟：证明自测台能用。npm run e2e
 *
 * 检查四件事：
 * 1. 截图是真的——PNG 能被浏览器解码、尺寸等于视口、不是一片纯色；
 * 2. rpc 通——先把沙箱里的空文件夹打开成工作空间，documents.create 之后 documents.list 多出那一篇，
 *    这是「准备数据 + 断言」的最小闭环；
 * 3. 两种输入确实不同——逐字符键入产生 keydown 和 insertText，输入法上屏产生
 *    compositionstart / compositionupdate / compositionend，落进编辑框的字都对；
 * 4. 数据落在沙箱——daemon 自己的日志写的就是沙箱目录，并列出数据根里生成了什么。
 */
import assert from 'node:assert/strict'
import { readdir, readFile } from 'node:fs/promises'
import path from 'node:path'
import { withWem } from './harness.ts'

const PROBE_ID = 'wem-e2e-input-probe'
const t0 = performance.now()

await withWem(async (w) => {
  // ─── 1. 截图 ───
  const file = await w.shot('smoke')
  const png = await readFile(file)
  const image = await w.page.evaluate(decodePng, `data:image/png;base64,${png.toString('base64')}`)
  const viewport = w.page.viewport()
  assert.ok(viewport !== null)
  assert.deepEqual({ width: image.width, height: image.height }, viewport, '截图尺寸应等于视口')
  assert.ok(image.colors >= 64, `截图只有 ${image.colors} 种颜色，像一张空图`)
  assert.ok(image.dominantShare < 0.98, `截图 ${(image.dominantShare * 100).toFixed(1)}% 是同一种颜色，像一张空图`)
  console.log(`截图  ${file}`)
  console.log(
    `      ${image.width}x${image.height}，采样到 ${image.colors} 种颜色，最大同色占比 ${(image.dominantShare * 100).toFixed(1)}%`,
  )
  // 截图给看得见的人，文字给看不见的人：首屏上的文字原样摘几行出来
  const visibleText = await w.page.evaluate(() => document.body.innerText)
  console.log(`首屏  ${visibleText.split('\n').map((l) => l.trim()).filter(Boolean).slice(0, 8).join(' | ')}`)

  // ─── 2. rpc ───
  type DocList = { documents: { doc_id: string; title: string }[] }
  type WorkspaceInfo = { id: string; root: string; name: string }
  // 文档都住在一个工作空间里：先把沙箱里那个空文件夹初始化成工作空间，拿到它的句柄
  const opened = await w.rpc<{ workspace: WorkspaceInfo }>('workspaces.init', { path: w.workspaceDir })
  assert.equal(opened.workspace.name, 'workspace', 'workspaces.init 交回的 name 应是文件夹的名字')
  const workspace = opened.workspace.id
  const listed = await w.rpc<{ workspaces: WorkspaceInfo[] }>('workspaces.list')
  assert.deepEqual(listed.workspaces.map((s) => s.id), [workspace], 'workspaces.list 应正好列出让刚打开的那一个')
  console.log(`rpc   workspaces.init 初始化 ${opened.workspace.root}，句柄 ${workspace}；workspaces.list 列出 ${listed.workspaces.length} 个`)
  const before = await w.rpc<DocList>('documents.list', { workspace })
  assert.ok(Array.isArray(before.documents), 'documents.list 应返回 { documents: [...] }')
  await w.rpc('documents.create', { workspace, title: 'e2e 冒烟' })
  const after = await w.rpc<DocList>('documents.list', { workspace })
  assert.equal(after.documents.length, before.documents.length + 1)
  assert.equal(after.documents.at(-1)?.title, 'e2e 冒烟')
  console.log(
    `rpc   documents.create 后 documents.list 从 ${before.documents.length} 篇变成 ${after.documents.length} 篇，最新一篇「${after.documents.at(-1)?.title}」`,
  )

  // ─── 3. 输入 ───
  await w.page.evaluate(mountProbe, PROBE_ID)
  await w.type('ab')
  const typed = await w.page.evaluate(takeProbeEvents)
  await w.commitText('你好')
  const committed = await w.page.evaluate(takeProbeEvents)
  const text = await w.page.evaluate(probeText, PROBE_ID)
  await w.page.evaluate(unmountProbe, PROBE_ID)

  assert.ok(typed.includes('keydown:a') && typed.includes('keydown:b'), `逐字符键入应有 keydown：${typed.join(' ')}`)
  assert.ok(typed.every((e) => !e.startsWith('composition')), `逐字符键入不该有 composition 事件：${typed.join(' ')}`)
  assert.ok(typed.includes('input:insertText'), `逐字符键入应有 insertText：${typed.join(' ')}`)
  const composition = committed.filter((e) => e.startsWith('composition'))
  assert.ok(composition[0] === 'compositionstart', `上屏应以 compositionstart 开始：${committed.join(' ') || '（没有任何事件）'}`)
  assert.ok(composition.at(-1)?.startsWith('compositionend'), `上屏应以 compositionend 结束：${committed.join(' ')}`)
  assert.ok(composition.some((e) => e.startsWith('compositionupdate')), `上屏应有 compositionupdate：${committed.join(' ')}`)
  assert.ok(committed.includes('input:insertCompositionText'), `上屏应有 insertCompositionText：${committed.join(' ')}`)
  assert.ok(committed.every((e) => !e.startsWith('keydown')), `上屏不该有 keydown：${committed.join(' ')}`)
  assert.equal(text, 'ab你好', '编辑框最终内容')
  console.log(`输入  键入「ab」：${typed.join(' ')}`)
  console.log(`      上屏「你好」：${committed.join(' ')}`)
  console.log(`      编辑框内容：「${text}」`)

  // ─── 4. 沙箱 ───
  const logsDir = path.join(w.dataDir, 'logs')
  const logFile = (await readdir(logsDir)).filter((f) => f.startsWith('wem-daemon.log')).sort().at(-1)
  assert.ok(logFile, `沙箱里应有 daemon 日志：${logsDir}`)
  const initialized = (await readFile(path.join(logsDir, logFile), 'utf8'))
    .split('\n')
    .find((line) => line.includes('logging initialized'))
  assert.ok(initialized?.includes(`logs=${logsDir}`), `daemon 日志应写在沙箱里：${initialized}`)
  console.log(`数据  ${w.dataDir}`)
  console.log(`      ${(await readdir(w.dataDir)).sort().join('  ')}`)
  console.log(`      daemon 自报：${initialized}`)
})

console.log(`\n冒烟通过，总用时 ${Math.round(performance.now() - t0)} ms`)

// ─── 页面侧函数 ──────────────────────────────────────────────────
// puppeteer 把函数源码序列化后送进页面执行：引用不到模块里的东西，需要的值经参数传入。

/** 把截图当图片加载、画到 canvas 读像素：能解码、尺寸对、颜色不是一片纯色，截图才是真的 */
function decodePng(dataUrl: string): Promise<{ width: number; height: number; colors: number; dominantShare: number }> {
  return new Promise((resolve, reject) => {
    const img = new Image()
    img.onerror = () => reject(new Error('截图无法解码'))
    img.onload = () => {
      const canvas = document.createElement('canvas')
      canvas.width = img.width
      canvas.height = img.height
      const ctx = canvas.getContext('2d')
      if (!ctx) {
        reject(new Error('拿不到 2d context'))
        return
      }
      ctx.drawImage(img, 0, 0)
      const { data } = ctx.getImageData(0, 0, canvas.width, canvas.height)
      const counts = new Map<number, number>()
      let samples = 0
      // 每隔 7 个像素采一个：统计颜色种类用不着全采
      for (let i = 0; i < data.length; i += 4 * 7) {
        const key = (data[i] << 16) | (data[i + 1] << 8) | data[i + 2]
        counts.set(key, (counts.get(key) ?? 0) + 1)
        samples++
      }
      let dominant = 0
      for (const n of counts.values()) dominant = Math.max(dominant, n)
      resolve({ width: img.width, height: img.height, colors: counts.size, dominantShare: dominant / samples })
    }
    img.src = dataUrl
  })
}

type ProbeWindow = Window & { __wemE2eEvents?: string[] }

/** 挂一个独立的 contenteditable 当输入探针，记下 keydown / composition / input 的事件序列 */
function mountProbe(id: string): void {
  const el = document.createElement('div')
  el.id = id
  el.contentEditable = 'true'
  el.style.cssText =
    'position:fixed;left:16px;top:16px;width:480px;min-height:40px;padding:8px;background:#fff;color:#000;font:16px sans-serif;z-index:2147483647;outline:2px solid red'
  const events: string[] = []
  const probeWindow = window as ProbeWindow
  probeWindow.__wemE2eEvents = events
  const inputType = (e: Event) => (e as InputEvent).inputType
  el.addEventListener('keydown', (e) => events.push(`keydown:${e.key}`))
  el.addEventListener('compositionstart', () => events.push('compositionstart'))
  el.addEventListener('compositionupdate', (e) => events.push(`compositionupdate:${e.data}`))
  el.addEventListener('compositionend', (e) => events.push(`compositionend:${e.data}`))
  el.addEventListener('beforeinput', (e) => events.push(`beforeinput:${inputType(e)}`))
  el.addEventListener('input', (e) => events.push(`input:${inputType(e)}`))
  document.body.appendChild(el)
  el.focus()
}

/** 取走并清空探针记下的事件 */
// 必须原地清空：监听器闭包里握着的是同一个数组，换成新数组后面的事件就记到了没人看的地方
function takeProbeEvents(): string[] {
  const events = (window as ProbeWindow).__wemE2eEvents
  return events === undefined ? [] : events.splice(0)
}

function probeText(id: string): string {
  return document.getElementById(id)?.textContent ?? ''
}

function unmountProbe(id: string): void {
  document.getElementById(id)?.remove()
}