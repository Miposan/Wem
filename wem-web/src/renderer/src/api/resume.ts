/**
 * 续传位置 — 每个成员的事件看到第几条了
 *
 * 事件通知里带着纪元和序号。断线重连后重新订阅时带上它，内核从下一条接着补发；
 * 内核重启过或者隔得太久就补不了，这时订阅回的是一份完整快照。
 */

import type { AgentSnapshot } from './generated/AgentSnapshot'
import type { AgentStreamEvent } from './generated/AgentStreamEvent'
import type { EventCursor } from './generated/EventCursor'

const cursors = new Map<string, EventCursor>()

function key(sessionId: string, agentId: string): string {
  return `${sessionId}:${agentId}`
}

/** 收到一个成员的事件：记下看到第几条了 */
export function rememberEvent(event: AgentStreamEvent): void {
  cursors.set(key(event.session_id, event.agent_id), { epoch: event.epoch, seq: event.seq })
}

/** 取续传位置。没收到过这个成员的事件就没有 */
export function cursorOf(sessionId: string, agentId: string): EventCursor | undefined {
  return cursors.get(key(sessionId, agentId))
}

/**
 * 订阅回来一份快照。续传上了，位置不动，等补发的事件来更新；没续传上，界面从这份
 * 快照建起来，「看到第几条了」就是它记的那一条
 */
export function adoptSnapshot(sessionId: string, agentId: string, snapshot: AgentSnapshot): void {
  if (snapshot.resumed_from != null) return
  cursors.set(key(sessionId, agentId), { epoch: snapshot.stream_epoch, seq: snapshot.last_seq })
}