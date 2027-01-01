// 由服务端生成，不要手改：UPDATE_TYPES=1 cargo test -p muliao-server --lib typescript

export type Overview = { 
/**
 * 没归档的
 */
agents: Array<Agent>, 
/**
 * 最近有动静的在前
 */
sessions: Array<Line>, 
/**
 * 等用户处理的，早的在前
 */
todos: Array<Todo>, 
/**
 * 角标上的数
 */
badge: number, 
/**
 * 有未读通知指向的：会话、issue 在这里面就是未读
 */
unread: Array<Target>, };
export type Todo = { session: string, agent_name: string, 
/**
 * 时间线上的哪条回复、里面的第几个调用
 */
item: number, position: number, card: Card, 
/**
 * 什么时候问的，Unix 毫秒
 */
at: number, };
export type AnswerCard = { item: number, position: number, reply: CardReply, };
export type Card = { "kind": "questions", questions: Array<Question>, } | { "kind": "approval", title: string, what: string, };
export type Question = { 
/**
 * 完整的问题
 */
question: string, 
/**
 * 很短的标签，如「时间范围」
 */
header: string, 
/**
 * 2–6 个选项；用户总能选「其他」自己写，不要自己加「其他」
 */
options: Array<Choice>, 
/**
 * 可多选
 */
multi_select: boolean, };
export type Choice = { 
/**
 * 按钮上的短文字
 */
label: string, 
/**
 * 选它意味着什么（不明显时写）
 */
description: string, };
export type CardReply = { "kind": "chosen", answers: Array<Array<string>>, } | { "kind": "approved", always: boolean, } | { "kind": "declined", reason: string, };
export type File = { hash: string, name: string, mime: string, size: number, };
export type Attached = { hash: string, name: string, };
export type Waiting = { 
/**
 * 在等什么，给人看的
 */
what: string, 
/**
 * 从什么时候起，Unix 毫秒
 */
since: number, 
/**
 * 约好的唤醒在什么时候
 */
until: number | null, };
export type Thread = { session: string, name: string, agent: string, state: State, };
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
export type State = { "kind": "idle" } | { "kind": "running" } | { "kind": "waiting" } | { "kind": "failed", error: string, };
export type NewSession = { agent: string, text: string, 
/**
 * 已经传好的附件
 */
files: Array<Attached>, 
/**
 * `<服务商>:<模型名>`；不给就用 agent 的
 */
model?: string, };
export type Created = { id: string, };
export type Say = { text: string, 
/**
 * 已经传好的附件
 */
files: Array<Attached>, };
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
next: number, 
/**
 * 在等的事
 */
waits: Array<Waiting>, 
/**
 * 委派开出的会话
 */
threads: Array<Thread>, 
/**
 * 它自己是哪个会话委派开出的
 */
parent: string | null, };
export type Item = { id: number, 
/**
 * Unix 毫秒
 */
at: number, body: ItemBody, };
export type ItemBody = { "kind": "context", text: string, } | { "kind": "mail", from: string | null, text: string, files: Array<File>, } | { "kind": "reply", model: string, pieces: Array<Piece>, end: ReplyEnd, } | { "kind": "summary", text: string, } | { "kind": "notice", text: string, };
export type ReplyEnd = "complete" | "cut";
export type Piece = { "kind": "text", text: string, } | { "kind": "call", name: string, args: string, progress: CallProgress, };
export type CallProgress = { "kind": "waiting" } | { "kind": "asking_user", card: Card, } | { "kind": "asking_thread", session: string, agent: string, name: string, } | { "kind": "acting" } | { "kind": "done", text: string, is_error: boolean, files: Array<File>, };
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
export type Who = { agent: string | null, name: string, };
export type Status = "backlog" | "in_progress" | "in_review" | "blocked" | "done" | "cancelled";
export type Priority = "none" | "low" | "medium" | "high" | "urgent";
export type Issues = { 
/**
 * 最近有动静的在前；已经结束的只给最近一批
 */
issues: Array<Issue>, 
/**
 * 还有多少个结束的没给
 */
omitted: number, };
export type Issue = { id: number, title: string, status: Status, priority: Priority, owner: Who | null, assignee: Who | null, upstream: Array<number>, standing: Standing, 
/**
 * 指派的 agent 处理它的会话
 */
session: string | null, 
/**
 * Unix 毫秒
 */
at: number, };
export type Standing = "closed" | "with_user" | "working" | "stalled" | "waiting" | "parked";
export type IssueDetail = { issue: Issue, description: string, 
/**
 * 谁在处理、在等什么
 */
handling: string, upstream: Array<IssueLink>, downstream: Array<IssueLink>, events: Array<IssueEvent>, workers: Array<IssueWorker>, };
export type IssueLink = { id: number, status: Status, };
export type IssueEvent = { id: number, 
/**
 * Unix 毫秒
 */
at: number, who: string, what: string, 
/**
 * 评论、错误等的正文
 */
body: string | null, 
/**
 * 说的话，而不是改动
 */
said: boolean, 
/**
 * 在哪个会话里做的
 */
session: string | null, };
export type IssueWorker = { session: string, agent: string, 
/**
 * 新的动态投给它
 */
current: boolean, state: State, };
export type NewIssue = { title: string, description: string, status: Status, priority: Priority, owner: string, assignee: AssignTo, upstream: Array<number>, };
export type AssignTo = { "kind": "nobody" } | { "kind": "user" } | { "kind": "agent", id: string, };
export type IssueCreated = { id: number, };
export type IssueAction = { "kind": "comment", text: string, } | { "kind": "edit" } & IssueEdit | { "kind": "approve" } | { "kind": "send_back", reason: string, } | { "kind": "start" } | { "kind": "stop", status: Status, message: string | null, } | { "kind": "replace_session", session: string, } | { "kind": "delete" };
export type IssueEdit = { title?: string, description?: string, status?: Status, priority?: Priority, owner?: string, assignee?: AssignTo, upstream: Array<number>, };
export type Trigger = { id: string, name: string, agent: Who, prompt: string, how: How, phase: Phase, 
/**
 * 上一次开的会话没做完，连续跳过了几次
 */
skipped: number, last_session: string | null, 
/**
 * Unix 毫秒
 */
last_fired: number | null, fault: Fault | null, };
export type How = { "kind": "schedule", 
/**
 * 5 段 cron（分 时 日 月 周），如 `0 9 * * 1-5`；用平台配置的时区
 */
cron: string, 
/**
 * 触发前先跑的检查，省得没事也开会话
 */
check: Check | null, } | { "kind": "once", 
/**
 * ISO 8601，如 `2027-03-01T09:30`；不带时区就用平台配置的。必须在将来
 */
at: string, check: Check | null, } | { "kind": "stream", 
/**
 * bash 命令，在 agent 的工作目录里跑。断线重连、去重由它自己负责
 */
command: string, 
/**
 * 作为同名环境变量注入的 secret
 */
secrets: Array<string>, 
/**
 * 第一个事件到了之后再等几秒，这期间的合在一起触发一次；省略是 5
 */
debounce_seconds: number, };
export type Check = { 
/**
 * bash 命令，只看它的标准输出
 */
command: string, fire_when: FireWhen, 
/**
 * 作为同名环境变量注入的 secret
 */
secrets: Array<string>, 
/**
 * 最多跑几秒；省略是 60
 */
timeout_seconds: number, };
export type FireWhen = "output" | "changed";
export type Phase = { "kind": "off" } | { "kind": "on", 
/**
 * 什么时候到期，Unix 毫秒；常驻流没有
 */
next: number | null, } | { "kind": "finished", at: number, missed: string | null, };
export type Fault = { error: string, 
/**
 * 从什么时候起，Unix 毫秒
 */
at: number, };
export type NewTrigger = { name: string, agent: string, prompt: string, how: How, enabled: boolean, };
export type TriggerAction = { "kind": "edit" } & TriggerEdit | { "kind": "run" } | { "kind": "delete" };
export type TriggerEdit = { name?: string, prompt?: string, how?: How, enabled?: boolean, };
export type TriggerDone = { 
/**
 * 立即运行开的会话
 */
session: string | null, 
/**
 * 立即运行了却没开会话，为什么
 */
quiet: string | null, };
export type Target = { "kind": "session", "id": string } | { "kind": "issue", "id": number } | { "kind": "trigger", "id": string } | { "kind": "inbox" };
export type Notice = { id: number, 
/**
 * Unix 毫秒
 */
at: number, title: string, body: string, target: Target, unread: boolean, };
export type ReadNotices = { "kind": "opened", target: Target, } | { "kind": "through", id: number, };
export type PushKey = { 
/**
 * 浏览器订阅时要的；服务端没配置推送就没有
 */
key: string | null, };
export type Device = { 
/**
 * 推送服务给这台设备的地址
 */
endpoint: string, 
/**
 * 设备的公钥和口令，base64url
 */
p256dh: string, auth: string, };
export type Histories = { 
/**
 * 有关键字按相关度，没有就按日期从新到旧
 */
entries: Array<HistoryEntry>, 
/**
 * 还有没列出来的
 */
more: boolean, 
/**
 * 记过历史的全部 agent，包括已经删除的
 */
agents: Array<Who>, };
export type HistoryEntry = { id: number, agent: Who, 
/**
 * YYYY-MM-DD
 */
day: string, title: string, summary: string, refs: Array<string>, importance: Importance, };
export type Importance = "routine" | "notable" | "major";
export type UsageReport = { 
/**
 * 每一天，从早到晚，没用过的也在；按服务端的时区
 */
days: Array<UsageDay>, };
export type UsageDay = { 
/**
 * YYYY-MM-DD
 */
day: string, totals: Array<UsageTotal>, };
export type UsageTotal = { agent: Who, model: string, requests: number, input: number, output: number, cache_read: number, cache_write: number, };
export type FoundSessions = { 
/**
 * 最近提到的在前
 */
sessions: Array<FoundSession>, 
/**
 * 还有没列出来的
 */
more: boolean, };
export type FoundSession = { line: Line, 
/**
 * 最近一次提到的地方
 */
excerpt: string, };
export type Models = { 
/**
 * 没指定模型的 agent 用哪个
 */
default: string, providers: Array<ModelProvider>, };
export type ModelProvider = { name: string, 
/**
 * 完整写法 `<服务商>:<模型名>`
 */
models: Array<string>, 
/**
 * 为什么查不到它的列表；这时名字写什么都收
 */
error: string | null, };
export type Voice = { available: boolean, };
export type Speech = { text: string, };
export type McpServer = { name: string, 
/**
 * 没有就是平台的，按规则给谁用
 */
owner: Who | null, enabled: boolean, transport: McpTransport, };
export type NewMcpServer = { name: string, 
/**
 * agent 编号；null 是平台的
 */
owner: string | null, enabled: boolean, transport: McpTransport, };
export type McpAction = { "kind": "edit" } & McpEdit | { "kind": "delete" };
export type McpEdit = { 
/**
 * agent 编号；空的是平台的
 */
owner?: string, enabled?: boolean, transport?: McpTransport, };
export type McpTransport = { "kind": "stdio", command: string, args: Array<string>, env: { [key in string]: string }, } | { "kind": "http", url: string, headers: { [key in string]: string }, };
export type McpTry = { 
/**
 * 以哪个 agent 的身份：用它的工作目录和它能用的 secret
 */
agent: string, };
export type McpFound = { tools: Array<McpToolLine>, 
/**
 * 哪些工具用不了、为什么
 */
problems: Array<string>, };
export type McpToolLine = { name: string, description: string, };
