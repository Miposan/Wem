/**
 * 文档包里的资源：图片、音频这些插进文档时存进包里。
 *
 * 存放走接口 assets.put，和别的改动一样带版本号。读的时候按工作空间、文档和资源 ID 向 daemon
 * 取，地址和 WebSocket 用同一个端口。
 */
import type { DocumentSnapshot } from '@/types/knowledge'
import { rpcMethods } from './generated/rpcMethods'
import { daemonHttpBase, wsClient } from './ws'

/** 把一个文件存进一篇文档的包里。交回改完的文档和这个资源的 ID。 */
export async function putAsset(
  workspace: string,
  docId: string,
  file: Blob,
  version: string | null = null,
): Promise<{ snapshot: DocumentSnapshot; assetId: string }> {
  const result = await wsClient.rpc<{ snapshot: DocumentSnapshot; asset_id: string }>(
    rpcMethods.assets_put,
    {
      workspace,
      doc_id: docId,
      version,
      mime: file.type || 'application/octet-stream',
      data: await base64(file),
    },
  )
  return { snapshot: result.snapshot, assetId: result.asset_id }
}

/** 一个资源在 daemon 上的地址。 */
export function assetUrl(workspace: string, docId: string, assetId: string): string {
  const part = encodeURIComponent
  return `${daemonHttpBase()}/assets/${part(workspace)}/${part(docId)}/${part(assetId)}`
}

/** 一个媒体块的地址：ref 是网址就用它，是资源 ID 就向 daemon 取。 */
export function mediaUrl(
  workspace: string | null,
  docId: string | null,
  ref: string | undefined,
): string {
  if (!ref) return ''
  if (/^https?:\/\//.test(ref)) return ref
  return workspace && docId ? assetUrl(workspace, docId, ref) : ''
}

async function base64(blob: Blob): Promise<string> {
  const bytes = new Uint8Array(await blob.arrayBuffer())
  let binary = ''
  // 一次传不了太多参数，三万个字节一段
  for (let at = 0; at < bytes.length; at += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(at, at + 0x8000))
  }
  return btoa(binary)
}
