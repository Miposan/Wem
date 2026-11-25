/**
 * 知识库的类型。
 *
 * 全部来自协议生成的那一份，这里只转出，不另写。块在文件里、接口上和这里是同一个
 * 形状：id、type、content、ref、props、children。
 */
import type { BlockNode } from '@/api/generated/BlockNode'

export type { BlockChange } from '@/api/generated/BlockChange'
export type { BlockNode }
export type { DocTree } from '@/api/generated/DocTree'
export type { DocumentSnapshot } from '@/api/generated/DocumentSnapshot'
export type { DocumentSummary } from '@/api/generated/DocumentSummary'
export type { Position } from '@/api/generated/Position'
export type { SearchHit } from '@/api/generated/SearchHit'
export type { WorkspaceInfo } from '@/api/generated/WorkspaceInfo'

/** 块的类型名，和协议里 BlockType 的变体一致，snake_case。 */
export type BlockType = BlockNode['type']
