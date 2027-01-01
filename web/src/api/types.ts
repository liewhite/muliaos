// 由服务端生成，不要手改：UPDATE_TYPES=1 cargo test -p muliao-server --lib typescript

export type Overview = { 
/**
 * 没归档的
 */
agents: Array<Agent>, 
/**
 * 最近有动静的在前
 */
sessions: Array<Line>, };
export type Agent = { id: string, name: string, description: string, team: string | null, };
export type Line = { id: string, agent: string, 
/**
 * 归档的 agent 也有名字
 */
agent_name: string, title: string, state: State, 
/**
 * Unix 毫秒
 */
at: number, };
export type State = { "kind": "idle" } | { "kind": "running" } | { "kind": "failed", error: string, };
export type NewSession = { agent: string, text: string, };
export type Created = { id: string, };
export type Say = { text: string, };
export type Event = { "kind": "overview" } | { "kind": "saved", saved: Saved, live: Live | null, } | { "kind": "live", live: Live, } | { "kind": "outputs", outputs: Array<Running>, } | { "kind": "gone" } | { "kind": "broken", error: string, };
export type Saved = { agent: string, state: State, 
/**
 * 还没交给模型的消息
 */
queued: Array<string>, 
/**
 * 新的或变了的条目，按编号换掉旧的
 */
items: Array<Item>, 
/**
 * 编号比它小的不会再变
 */
next: number, };
export type Item = { id: number, 
/**
 * Unix 毫秒
 */
at: number, body: ItemBody, };
export type ItemBody = { "kind": "context", text: string, } | { "kind": "mail", from: string | null, text: string, } | { "kind": "reply", model: string, pieces: Array<Piece>, end: ReplyEnd, } | { "kind": "summary", text: string, } | { "kind": "notice", text: string, };
export type ReplyEnd = "complete" | "cut";
export type Piece = { "kind": "text", text: string, } | { "kind": "call", name: string, args: string, progress: CallProgress, };
export type CallProgress = { "kind": "waiting" } | { "kind": "acting" } | { "kind": "done", text: string, is_error: boolean, };
export type Live = { doing: Doing, 
/**
 * 出了什么错，在等着重试
 */
retrying: string | null, };
export type Doing = { "kind": "replying", restarted: boolean, grown: Array<Grown>, } | { "kind": "compacting" };
export type Grown = { index: number, 
/**
 * 工具名；正文没有
 */
call: string | null, 
/**
 * true 就接在原来的后面，否则整段换掉
 */
append: boolean, text: string, };
export type Running = { item: number, 
/**
 * 是那条回复里的第几个调用
 */
position: number, output: string, };
