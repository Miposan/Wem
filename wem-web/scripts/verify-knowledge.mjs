// 端到端验证文档树 CRDT 同步：连 daemon，创建/查询/重命名/删除文档，验证 snapshot 往返。
// 用法：先启动 daemon（wem-kernel serve --port 6809），再 node scripts/verify-knowledge.mjs
//
// 这是 lib/loro 的 runtime 验证（snapshot 基线 + WS 增量 + ensureMergeableMap 字段级 LWW）。

import { LoroDoc } from 'loro-crdt'

const API = 'http://127.0.0.1:6809/api/v1'
const WS_URL = 'ws://127.0.0.1:6809/api/v1/knowledge/sync?doc=index'

const F = {
  docId: 'doc_id',
  parent: 'parent_doc_id',
  title: 'title',
  created: 'created',
  modified: 'modified',
  author: 'author',
}

/** 打开 index 副本：snapshot 建基线 + 连 WS sync */
async function openIndex() {
  const doc = new LoroDoc()
  const res = await fetch(`${API}/knowledge/snapshot/index`)
  if (res.ok) {
    const bytes = new Uint8Array(await res.arrayBuffer())
    if (bytes.byteLength > 0) doc.import(bytes)
  }
  let lastVersion = doc.oplogVersion()

  const ws = new WebSocket(WS_URL)
  ws.binaryType = 'arraybuffer'
  await new Promise((resolve, reject) => {
    ws.onopen = resolve
    ws.onerror = () => reject(new Error(`WS 连接失败: ${WS_URL}`))
  })
  ws.onmessage = (e) => {
    if (e.data instanceof ArrayBuffer) {
      doc.import(new Uint8Array(e.data))
      lastVersion = doc.oplogVersion()
    }
  }

  return {
    doc,
    ws,
    flush() {
      const update = doc.export({ mode: 'update', from: lastVersion })
      lastVersion = doc.oplogVersion()
      if (update.byteLength > 0) ws.send(update)
    },
    close() {
      ws.close()
    },
  }
}

const docs = (doc) => doc.getMap('documents')
const listIds = (doc) => Object.keys(docs(doc).getShallowValue())
const field = (doc, id, key) => docs(doc).ensureMergeableMap(id).get(key)

async function main() {
  console.log('1. 连 daemon + snapshot 基线')
  const idx = await openIndex()
  console.log('   初始文档:', listIds(idx.doc))

  console.log('2. 创建 alpha + beta（beta 父=alpha）+ gamma（根）')
  const now = new Date().toISOString()
  for (const [id, title, parent] of [
    ['alpha', '文档A', null],
    ['beta', '文档B', 'alpha'],
    ['gamma', '文档C', null],
  ]) {
    const f = docs(idx.doc).ensureMergeableMap(id)
    f.set(F.docId, id)
    f.set(F.title, title)
    if (parent) f.set(F.parent, parent)
    f.set(F.created, now)
    f.set(F.modified, now)
    f.set(F.author, 'runtime-test')
  }
  idx.flush()
  await wait(600)
  console.log('   创建后:', listIds(idx.doc))

  console.log('3. 重连（新副本）验证 daemon 持久了文档 + 字段')
  const idx2 = await openIndex()
  console.log('   重连文档:', listIds(idx2.doc))
  console.log('   alpha.title:', field(idx2.doc, 'alpha', F.title))
  console.log('   beta.parent:', field(idx2.doc, 'beta', F.parent))
  idx2.close()

  console.log('4. 字段级 LWW：副本甲改 alpha.title，副本乙改 alpha.author（不同字段）')
  const a = await openIndex()
  const b = await openIndex()
  docs(a.doc).ensureMergeableMap('alpha').set(F.title, '改后的A')
  docs(b.doc).ensureMergeableMap('alpha').set(F.author, 'user:b')
  a.flush()
  b.flush()
  await wait(800)
  console.log('   甲视角 title:', field(a.doc, 'alpha', F.title), '| author:', field(a.doc, 'alpha', F.author))
  console.log('   乙视角 title:', field(b.doc, 'alpha', F.title), '| author:', field(b.doc, 'alpha', F.author))
  a.close()
  b.close()

  console.log('5. 删除 alpha（观察 beta：CRDT 模式下 LoroMap.delete 只删 alpha，beta 的 parent 悬空 → 孤儿）')
  docs(idx.doc).delete('alpha')
  idx.flush()
  await wait(600)
  const idx3 = await openIndex()
  console.log('   删除后文档:', listIds(idx3.doc))
  console.log('   beta 还在? parent:', field(idx3.doc, 'beta', F.parent), '（指向已删的 alpha = 孤儿，应用层 buildTree 处理）')
  idx3.close()

  console.log('6. 清理：删 beta + gamma')
  docs(idx.doc).delete('beta')
  docs(idx.doc).delete('gamma')
  idx.flush()
  await wait(500)
  const idx4 = await openIndex()
  console.log('   最终文档:', listIds(idx4.doc))
  idx4.close()

  idx.close()
  console.log('\n✓ 验证完成')
}

function wait(ms) {
  return new Promise((r) => setTimeout(r, ms))
}

main().catch((e) => {
  console.error('✗ 验证失败:', e)
  process.exit(1)
})
