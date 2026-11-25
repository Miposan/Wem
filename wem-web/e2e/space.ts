/**
 * 工作空间场景：node e2e/workspace.ts
 *
 * 打开一个文件夹成为工作空间，建一篇文档。页面比工作空间先打开，侧栏要靠 workspaces.changed 重新列一遍
 * 才看得见它。点开侧栏里那一篇，在编辑器里用输入法上屏打一段中文，按回车另起一块，再打
 * 一行；等后端存下来的树和打进去的一样，截图。
 */
import { setTimeout as sleep } from 'node:timers/promises'
import { withWem, type Wem } from './harness.ts'

const TITLE = '工作空间场景'
const FIRST = '这是第一段中文，用输入法上屏。'
const SECOND = '回车之后的第二行。'
const WAIT_MS = 10_000

interface WorkspaceInfo {
  id: string
  root: string
  name: string
}

interface Snapshot {
  document: { children: { type: string; content: string | null }[] }
  version: string
}

const t0 = performance.now()

await withWem(async (w) => {
  // ─── 1. 初始化工作空间、建文档 ───
  const { workspace } = await w.rpc<{ workspace: WorkspaceInfo }>('workspaces.init', { path: w.workspaceDir })
  const { document: created } = await w.rpc<{ document: { id: string } }>('documents.create', {
    workspace: workspace.id,
    title: TITLE,
  })
  console.log(`工作空间  ${workspace.name}（${workspace.root}），句柄 ${workspace.id}`)
  console.log(`      文档 ${created.id}「${TITLE}」`)

  // ─── 2. 侧栏 ───
  // 页面打开时一个工作空间都没有，工作空间和文档都是走 RPC 开的、建的：切换器靠 workspaces.changed
  // 认出它，列表靠 document.changed 列出那一篇
  await w.page.evaluate(() => document.querySelector<HTMLButtonElement>('button[title="文档"]')?.click())
  await w.page.waitForFunction(
    (root) => [...document.querySelectorAll('button')].some((b) => b.title === root),
    { timeout: WAIT_MS },
    workspace.root,
  )
  await w.page.waitForFunction(
    (title) => [...document.querySelectorAll('nav button')].some((b) => b.textContent?.trim() === title),
    { timeout: WAIT_MS },
    TITLE,
  )
  console.log('侧栏  切换器显示了工作空间，列表里有那一篇文档')
  console.log(`截图  ${await w.shot('workspace-sidebar')}`)

  // ─── 3. 打开它、打字 ───
  await w.page.evaluate((title) => {
    const button = [...document.querySelectorAll<HTMLButtonElement>('nav button')].find(
      (b) => b.textContent?.trim() === title,
    )
    button?.click()
  }, TITLE)
  await w.page.waitForFunction(
    (title) => (document.querySelector('main input') as HTMLInputElement | null)?.value === title,
    { timeout: WAIT_MS },
    TITLE,
  )
  // 新文档是一棵空树：点一下正文下面的空白，编辑器放下第一个段落
  await w.page.click('.wem-editor-root')
  await w.page.waitForFunction(
    () => document.activeElement?.classList.contains('wem-paragraph') ?? false,
    { timeout: WAIT_MS },
  )
  await w.commitText(FIRST)
  await w.page.keyboard.press('Enter')
  await w.page.waitForFunction(
    () => document.querySelectorAll('.wem-paragraph').length === 2,
    { timeout: WAIT_MS },
  )
  await w.commitText(SECOND)
  console.log('输入  上屏「' + FIRST + '」，回车，再上屏「' + SECOND + '」')

  // ─── 4. 后端存下来的 ───
  const snapshot = await waitSaved(w, workspace.id, created.id)
  console.log(`落盘  版本 ${snapshot.version.slice(0, 12)}…，根下的块：${JSON.stringify(snapshot.document.children.map((b) => b.content))}`)

  // ─── 5. 截图 ───
  const file = await w.shot('workspace-editor')
  console.log(`截图  ${file}`)
  const visible = await w.page.evaluate(() => document.body.innerText)
  console.log(`首屏  ${visible.split('\n').map((l) => l.trim()).filter(Boolean).slice(0, 10).join(' | ')}`)
})

console.log(`\n工作空间场景通过，总用时 ${Math.round(performance.now() - t0)} ms`)

/** 正文是停手 300 毫秒后发的：轮询 documents.get，直到树和打进去的一样 */
async function waitSaved(w: Wem, workspace: string, docId: string): Promise<Snapshot> {
  const expected = [FIRST, SECOND]
  const deadline = Date.now() + WAIT_MS
  for (;;) {
    const snapshot = await w.rpc<Snapshot>('documents.get', { workspace, doc_id: docId })
    const texts = snapshot.document.children.map((b) => b.content)
    if (texts.length === expected.length && texts.every((text, i) => text === expected[i])) return snapshot
    if (Date.now() > deadline) {
      throw new Error(`后端存下来的树和打进去的不一样：${JSON.stringify(texts)}`)
    }
    await sleep(200)
  }
}