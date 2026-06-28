/**
 * blockTree —— Block 类型相关属性的安全访问 + 占位构造 + 物理树组装。
 *
 * 后端 Block 用 `block_type`（snake_case 字符串枚举）+ `properties`（JSON map）
 * 表达类型与类型参数（heading.level / code_block.language / list.ordered / ...），
 * 类型标识与类型参数解耦（见 kernel `model/block_type.rs`）。
 *
 * 本文件是编辑器对 Block 的**唯一**操作入口：
 * - **读取**类型参数（headingLevel / listOrdered / ...）：把动态 properties 收敛为强类型
 * - **构造**占位 Block（makeBlock）：编辑器乐观更新用
 * - **组装**物理树（buildBlockTree）：扁平 Block[] → 按 parent_block_id 填 children
 *
 * 不再有 BlockNode / union BlockType / 转换层 —— Block（@/types/knowledge）是唯一类型。
 */
import type { Block, BlockType } from '@/types/knowledge'

// ─── 类型参数读取（properties → 强类型）──────────────────────────

/** heading 层级（1-6；缺失默认 1） */
export function headingLevel(block: Block): number {
  const lv = block.properties.level
  return typeof lv === 'number' ? lv : Number(lv ?? 1)
}

/** list 是否有序（缺失默认 false） */
export function listOrdered(block: Block): boolean {
  return block.properties.ordered === true
}

/** code_block 语言（缺失默认 plaintext） */
export function codeLanguage(block: Block): string {
  const lang = block.properties.language
  return typeof lang === 'string' && lang.length > 0 ? lang : 'plaintext'
}

/** callout emoji（缺失默认 💡） */
export function calloutEmoji(block: Block): string {
  const e = block.properties.emoji
  return typeof e === 'string' && e.length > 0 ? e : '💡'
}

/** 资源引用块的 url（image/audio/video/iframe/embed）；兼容 url 与 src 两种键 */
export function mediaUrl(block: Block): string {
  const u = block.properties.url ?? block.properties.src
  return typeof u === 'string' ? u : ''
}

// ─── 占位 Block 构造 ─────────────────────────────────────────────

/**
 * 构造本地占位 Block（编辑器乐观更新用）。
 *
 * 时间戳 / author 留空：占位块仅在本地短暂存在，后端创建后由真实 Block 替换
 * （见 Commands 的 placeholder → realBlock 替换流程）。
 */
export function makeBlock(opts: {
  block_id: string
  block_type: BlockType
  doc_id: string
  content?: string
  properties?: Record<string, unknown>
  parent_block_id?: string
  children?: Block[]
}): Block {
  return {
    block_id: opts.block_id,
    block_type: opts.block_type,
    properties: opts.properties ?? {},
    content: opts.content,
    parent_block_id: opts.parent_block_id,
    doc_id: opts.doc_id,
    children: opts.children ?? [],
    created: '',
    modified: '',
    author: '',
  }
}

// ─── 扁平 Block[] → 物理树 ───────────────────────────────────────

/**
 * 把后端扁平 Block[] 按 `parent_block_id` 组装为物理树（填充 children）。
 *
 * - 输入：`blocks.list` 返回的扁平数组（节点间仅靠 parent_block_id 引用）
 * - 输出：根 Block[]，每个 Block 的 children 已递归填充
 *
 * 拷贝节点（不污染原始扁平数组），按 block_id 索引 O(n) 组装。
 */
export function buildBlockTree(blocks: Block[]): Block[] {
  const byId = new Map<string, Block>()
  for (const b of blocks) {
    byId.set(b.block_id, { ...b, children: [] })
  }
  const roots: Block[] = []
  for (const node of byId.values()) {
    const pid = node.parent_block_id
    if (pid && byId.has(pid)) {
      byId.get(pid)!.children!.push(node)
    } else {
      roots.push(node)
    }
  }
  return roots
}
