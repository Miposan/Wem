/** block_type union 属性安全访问 helper（适配老编辑器） */
export function getBlockTypeProp(bt: { type: string; [k: string]: unknown }, key: string): string {
  return String(bt[key] ?? '')
}
export function getBlockTypePropNum(bt: { type: string; [k: string]: unknown }, key: string): number {
  return Number(bt[key] ?? 0)
}
