/**
 * KnowledgeSync — 前端 CRDT 同步客户端
 *
 * 每个 docId（`"index"` 同步文档树索引；其余同步该 doc_id 的内容）对应一个
 * `LoroDoc` 副本：冷启动 GET snapshot → import 建基线 → 连 WS sync 双向收发增量 update。
 *
 * daemon 是中转 + 持久化权威（agent 已分离，server 端不产生编辑）。
 * - 本地编辑后调 `flush()`：`export({mode:'update', from: lastVersion})` 推 WS
 * - 远程 update 经 WS 收到 → `import` → 推进 lastVersion（避免回声）
 * - `doc.subscribe` 通知 React 重渲染
 *
 * 副本内部结构由 docId 决定：index = LoroMap（文档树），其余 = LoroTree（内容树）。
 * sync 本身只 import/export 字节，不关心内部是 Map 还是 Tree。
 */

import { LoroDoc } from 'loro-crdt'
import { CONTENT_TREE, INDEX_DOC_ID } from './constants'

const API_BASE = '/api/v1'

function wsBaseUrl(): string {
  const override = import.meta.env.VITE_KNOWLEDGE_WS
  if (typeof override === 'string' && override.length > 0) return override
  const proto = location.protocol === 'https:' ? 'wss' : 'ws'
  return `${proto}://${location.host}`
}

type Version = ReturnType<LoroDoc['oplogVersion']>

interface DocEntry {
  doc: LoroDoc
  ws: WebSocket | null
  lastVersion: Version
  listeners: Set<() => void>
  ready: Promise<void>
  unsub: () => void
}

class KnowledgeSync {
  private entries = new Map<string, DocEntry>()

  ensureDoc(docId: string): Promise<void> {
    const existing = this.entries.get(docId)
    if (existing) return existing.ready
    const entry = this.createEntry(docId)
    this.entries.set(docId, entry)
    return entry.ready
  }

  getDoc(docId: string): LoroDoc {
    const e = this.entries.get(docId)
    if (!e) throw new Error(`knowledge doc "${docId}" 未就绪，请先 await ensureDoc`)
    return e.doc
  }

  subscribe(docId: string, cb: () => void): () => void {
    const e = this.entries.get(docId)
    if (!e) return () => {}
    e.listeners.add(cb)
    return () => {
      e.listeners.delete(cb)
    }
  }

  flush(docId: string): void {
    const e = this.entries.get(docId)
    if (!e?.ws || e.ws.readyState !== WebSocket.OPEN) return
    const update = e.doc.export({ mode: 'update', from: e.lastVersion })
    e.lastVersion = e.doc.oplogVersion()
    if (update.byteLength > 0) e.ws.send(update)
  }

  private createEntry(docId: string): DocEntry {
    const doc = new LoroDoc()
    // 内容树（block）启用 fractional index 排序；文档树（map）无需
    if (docId !== INDEX_DOC_ID) {
      doc.getTree(CONTENT_TREE).enableFractionalIndex(0)
    }

    const entry: DocEntry = {
      doc,
      ws: null,
      lastVersion: doc.oplogVersion(),
      listeners: new Set(),
      ready: Promise.resolve(),
      unsub: () => {},
    }

    entry.unsub = doc.subscribe(() => {
      entry.listeners.forEach((cb) => cb())
    })

    entry.ready = (async () => {
      try {
        const res = await fetch(`${API_BASE}/knowledge/snapshot/${encodeURIComponent(docId)}`)
        if (res.ok) {
          const bytes = new Uint8Array(await res.arrayBuffer())
          if (bytes.byteLength > 0) {
            doc.import(bytes)
            entry.lastVersion = doc.oplogVersion()
          }
        }
      } catch (err) {
        console.warn(`[knowledge] snapshot[${docId}] 拉取失败:`, err)
      }

      const ws = new WebSocket(
        `${wsBaseUrl()}${API_BASE}/knowledge/sync?doc=${encodeURIComponent(docId)}`,
      )
      ws.binaryType = 'arraybuffer'
      ws.onmessage = (ev) => {
        if (!(ev.data instanceof ArrayBuffer)) return
        try {
          doc.import(new Uint8Array(ev.data))
          entry.lastVersion = doc.oplogVersion()
        } catch (err) {
          console.warn(`[knowledge] sync[${docId}] import 失败:`, err)
        }
      }
      ws.onerror = (ev) => console.warn(`[knowledge] sync[${docId}] ws error`, ev)

      await new Promise<void>((resolve) => {
        if (ws.readyState === WebSocket.OPEN) resolve()
        else ws.addEventListener('open', () => resolve(), { once: true })
      })
      entry.ws = ws
    })()

    return entry
  }
}

export const knowledgeSync = new KnowledgeSync()
