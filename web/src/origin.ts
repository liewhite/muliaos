// 消息从哪来：服务端只给一个文字标签（sessions 的 Mail::other），这里按它的写法认。
// 标签在服务端这几处起名：sessions/waits.rs（后台任务、委派回报、唤醒、定时检查）、triggers（触发器 …）、board（issue …）、sessions/tools.rs（agent …）。

/** 平台投来的事件：会话里折起来，只露第一行。 */
const EVENTS = ['后台任务 ', '委派给 ', '你约的唤醒', '定时检查（']
export const isEvent = (from: string) => EVENTS.some((e) => from.startsWith(e))

/** 会话列表上的来源标签：第一条消息从哪来；null 是用户发的。 */
export function originTag(from: string | null): string {
  if (from === null) return '对话'
  if (from.startsWith('触发器')) return '触发'
  if (from.startsWith('issue')) return 'Issue'
  if (from.startsWith('agent ')) return '委派'
  return from
}
