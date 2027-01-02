// 消息从哪来：服务端给的 Origin 怎么显示。
import type { Origin } from './api/types'

/** 平台投来的事件：会话里折起来，只露第一行。 */
const EVENT: Record<Origin, boolean> = { trigger: false, issue: false, agent: false, cli: false, job: true, thread: true, wake: true, check: true }
export const isEvent = (origin: Origin) => EVENT[origin]

const TAG: Record<Origin, string> = { trigger: '触发', issue: 'Issue', agent: '委派', job: '后台任务', thread: 'thread 回报', wake: '唤醒', check: '定时检查', cli: '命令行' }

/** 会话列表上的来源标签：第一条消息从哪来；null 是用户发的。 */
export const originTag = (from: Origin | null): string => (from === null ? '对话' : TAG[from])
