/**
 * asset API — 资源（图片/音频/视频/文件）上传与访问。
 *
 * ⚠ 后端 assets 上传服务尚未实现（daemon 暂无 `/assets` 路由）。
 * `uploadAsset` 当前抛出 NotImplementedError，调用方（ImageBlock /
 * useImageHandlers）应捕获并提示用户。后端落地后在此切换为真实 HTTP 上传。
 */

/** 上传资源文件，返回可引用的相对路径（如 `assets/xxx.png`）。 */
export async function uploadAsset(file: File): Promise<string> {
  void file // TODO(backend): 实现 daemon `/api/v1/assets` 上传路由（落盘 + 返回 token/path）
  throw new Error('资源上传尚未实现（后端 assets 服务待落地）')
}

/**
 * 把资源相对路径转换为可访问的 URL。
 *
 * 后端 assets 路由落地前仅作格式归一化；落地后由 daemon 静态托管 `assets/` 前缀。
 */
export function getAssetUrl(relativePath: string): string {
  return `/api/v1/assets/${relativePath.replace(/^assets\//, '')}`
}
