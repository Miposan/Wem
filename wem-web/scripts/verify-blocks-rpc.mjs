// 端到端验证 block JSON-RPC（物理树 + 定位 create + move target + update）
// 用法：先 wem-kernel serve --port 6809，再 node scripts/verify-blocks-rpc.mjs
const WS_URL = 'ws://127.0.0.1:6809/ws'

const ws = new WebSocket(WS_URL)
let nextId = 0
const pending = new Map()
const notes = []

ws.onmessage = (e) => {
  const msg = JSON.parse(e.data)
  if (msg.id != null && pending.has(msg.id)) {
    pending.get(msg.id)(msg)
    pending.delete(msg.id)
  }
}

function rpc(method, params = {}) {
  return new Promise((resolve, reject) => {
    const id = ++nextId
    pending.set(id, (msg) => {
      if (msg.error) reject(new Error(`${method}: ${msg.error.message}`))
      else resolve(msg.result)
    })
    ws.send(JSON.stringify({ jsonrpc: '2.0', id, method, params }))
    setTimeout(() => {
      if (pending.has(id)) {
        pending.delete(id)
        reject(new Error(`${method} 超时`))
      }
    }, 3000)
  })
}

function check(name, cond, extra = '') {
  notes.push(`${cond ? '✓' : '✗'} ${name}${extra ? ' — ' + extra : ''}`)
  if (!cond) process.exitCode = 1
}

async function main() {
  await new Promise((r, j) => {
    ws.onopen = r
    ws.onerror = () => j(new Error(`连接 ${WS_URL} 失败，确认 wem-kernel serve 已启动`))
  })

  const docId = 'verify-blocks-' + Date.now()
  await rpc('documents.create', { doc_id: docId, title: 'blocks 验证' })

  // 1. 定位 create：A，然后 B after A，C before B → 顺序 A C B
  const a = await rpc('blocks.create', { doc_id: docId, block_id: 'A', block_type: 'paragraph', content: 'A' })
  check('create A', a.block_id === 'A')

  const b = await rpc('blocks.create', { doc_id: docId, block_id: 'B', block_type: 'paragraph', content: 'B', after: 'A' })
  check('create B after A', b.block_id === 'B')

  const c = await rpc('blocks.create', { doc_id: docId, block_id: 'C', block_type: 'paragraph', content: 'C', before: 'B' })
  check('create C before B', c.block_id === 'C')

  let list = (await rpc('blocks.list', { doc_id: docId })).blocks
  // 根块 DFS 前序顺序（Loro fractional index）
  check('顺序 A C B（定位 create）', list.map(b => b.block_id).join(',') === 'A,C,B', list.map(b => b.block_id).join(','))

  // 2. properties：heading level
  const h = await rpc('blocks.create', { doc_id: docId, block_id: 'H', block_type: 'heading', content: '标题', properties: { level: 3 } })
  check('heading properties.level', h.properties?.level === 3, JSON.stringify(h.properties))

  // 3. update（type + content + properties 组合）
  await rpc('blocks.update', { doc_id: docId, block_id: 'H', block_type: 'code_block', content: 'let x = 1', properties: { language: 'rust' } })
  const hGet = (await rpc('blocks.get', { doc_id: docId, block_id: 'H' })).block
  check('update → code_block', hGet.block_type === 'code_block', hGet.block_type)
  check('update → content', hGet.content === 'let x = 1', hGet.content)
  check('update → properties.language', hGet.properties?.language === 'rust', JSON.stringify(hGet.properties))

  // 4. move：D → after A（线性重排）
  await rpc('blocks.create', { doc_id: docId, block_id: 'D', block_type: 'paragraph', content: 'D' })
  await rpc('blocks.move', { doc_id: docId, block_id: 'D', after: 'A' })
  list = (await rpc('blocks.list', { doc_id: docId })).blocks
  const order = list.map(b => b.block_id).join(',')
  check('move D after A → 顺序 A D ...', order.startsWith('A,D'), order)

  // 5. 列表缩进：把 B 移到 A 后并设为 indent=1（平铺语义，非物理子块）
  await rpc('blocks.move', { doc_id: docId, block_id: 'B', after: 'A', indent: 1 })
  const bAfter = (await rpc('blocks.get', { doc_id: docId, block_id: 'B' })).block
  check('set B indent=1', bAfter.indent === 1, bAfter.indent)

  // 6. delete
  await rpc('blocks.delete', { doc_id: docId, block_id: 'C' })
  const cGone = (await rpc('blocks.get', { doc_id: docId, block_id: 'C' })).block
  check('delete C', cGone === null, JSON.stringify(cGone))

  // 7. 全文搜索（FTS5）
  const searchDoc = 'search-' + Date.now()
  await rpc('documents.create', { doc_id: searchDoc, title: '搜索测试' })
  await rpc('blocks.create', { doc_id: searchDoc, block_id: 'S1', block_type: 'paragraph', content: 'Loro 是一个 CRDT 库' })
  await rpc('blocks.create', { doc_id: searchDoc, block_id: 'S2', block_type: 'paragraph', content: 'SQLite 支持全文搜索' })
  const hits = (await rpc('blocks.search', { query: 'Loro' })).blocks
  check('全文搜索命中 Loro', hits.length === 1 && hits[0].block_id === 'S1', JSON.stringify(hits.map(h => h.block_id)))
  const hits2 = (await rpc('blocks.search', { query: 'SQLite' })).blocks
  check('全文搜索命中 SQLite', hits2.length === 1 && hits2[0].block_id === 'S2', JSON.stringify(hits2.map(h => h.block_id)))
  await rpc('documents.delete', { id: searchDoc })

  await rpc('documents.delete', { id: docId })

  console.log(notes.join('\n'))
  console.log(notes.every((_, i) => notes[i].startsWith('✓')) ? '\n✅ 全部通过' : '\n❌ 存在失败')
  ws.close()
  process.exit(process.exitCode || 0)
}

main().catch((e) => {
  console.error('验证失败:', e.message)
  process.exit(1)
})
