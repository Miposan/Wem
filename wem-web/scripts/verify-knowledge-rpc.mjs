// 端到端验证 knowledge JSON-RPC（后端权威架构）：
// 连 /ws（JSON-RPC），rpc documents CRUD，验证后端 DocumentStore。
// 用法：先 wem-kernel.exe serve --port 6809，再 node scripts/verify-knowledge-rpc.mjs

const WS_URL = 'ws://127.0.0.1:6809/ws'

const ws = new WebSocket(WS_URL)
let nextId = 0
const pending = new Map()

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
    pending.set(id, resolve)
    ws.send(JSON.stringify({ jsonrpc: '2.0', id, method, params }))
    setTimeout(() => {
      if (pending.has(id)) {
        pending.delete(id)
        reject(new Error(`${method} 超时`))
      }
    }, 3000)
  })
}

const log = (label, v) => console.log(label, JSON.stringify(v))

async function main() {
  await new Promise((resolve, reject) => {
    ws.onopen = resolve
    ws.onerror = () => reject(new Error('WS 连接失败'))
  })

  log('list(初始):', (await rpc('documents.list')).result)
  log('create t1:', (await rpc('documents.create', { doc_id: 't1', title: '测试1' })).result)
  log('create t2(parent=t1):', (await rpc('documents.create', { doc_id: 't2', title: '子文档', parent: 't1' })).result)
  log('list:', (await rpc('documents.list')).result)
  log('get t1:', (await rpc('documents.get', { id: 't1' })).result)
  log('rename t1:', (await rpc('documents.rename', { id: 't1', title: '改名' })).result)
  log('move t2→根:', (await rpc('documents.move', { id: 't2', parent: null })).result)
  log('delete t1:', (await rpc('documents.delete', { id: 't1' })).result)
  log('list(最终):', (await rpc('documents.list')).result)

  ws.close()
  console.log('\n✓ knowledge JSON-RPC 验证完成')
}

main().catch((e) => {
  console.error('✗', e)
  process.exit(1)
})
