// 批量建块性能基准：每块 create 触发整篇文档 rebuild_tree_index
// 用法：node scripts/bench-blocks.mjs <块数>（默认 300）
const N = parseInt(process.argv[2] || '300', 10)

const ws = new WebSocket('ws://127.0.0.1:6809/ws')
let id = 0
const pending = new Map()

function rpc(method, params) {
  return new Promise((resolve, reject) => {
    const rid = String(++id)
    pending.set(rid, { resolve, reject })
    ws.send(JSON.stringify({ jsonrpc: '2.0', id: rid, method, params }))
  })
}

ws.onmessage = (ev) => {
  const msg = JSON.parse(ev.data)
  if (msg.id && pending.has(msg.id)) {
    const p = pending.get(msg.id)
    pending.delete(msg.id)
    if (msg.error) p.reject(new Error(msg.error.message))
    else p.resolve(msg.result)
  }
}

ws.onopen = async () => {
  try {
    const docId = 'bench-' + Date.now()
    await rpc('documents.create', { doc_id: docId, title: 'bench' })

    // 先建一个标题，其余都是段落
    await rpc('blocks.create', { doc_id: docId, block_id: 'h1', block_type: 'heading', content: '基准文档' })

    const t0 = Date.now()
    for (let i = 0; i < N; i++) {
      await rpc('blocks.create', { doc_id: docId, block_id: 'b' + i, block_type: 'paragraph', content: '第 ' + i + ' 行内容' })
    }
    const total = Date.now() - t0

    console.log(`创建 ${N} 块（含 ${N} 次 rebuild）：${total}ms，平均 ${(total / N).toFixed(2)}ms/块`)
    await rpc('documents.delete', { id: docId })
    process.exit(0)
  } catch (e) {
    console.error('失败:', e.message)
    process.exit(1)
  }
}
ws.onerror = (e) => { console.error('连接错误'); process.exit(1) }
