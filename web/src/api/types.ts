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
 * 等用户处理的卡，早的在前
 */
todos: Array<Todo>, 
/**
 * 交给用户、在等他处理的 issue，早交的在前
 */
handed: Array<Handed>, 
/**
 * 角标上的数：上面两样的件数加未读通知数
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
 * 答复时带上，见 [`AnswerCard`]
 */
mark: string, 
/**
 * 什么时候问的，Unix 毫秒
 */
at: number, };
export type Handed = { id: number, title: string, wanted: Wanted, 
/**
 * 哪个 agent 交给他的
 */
by: string | null, 
/**
 * 交接时说要他做什么
 */
said: string | null, 
/**
 * 什么时候交的，Unix 毫秒
 */
at: number, };
export type Wanted = "review" | "handle";
export type AnswerCard = { item: number, position: number, 
/**
 * 看到的是哪张卡：它的 `mark`
 */
mark: string, reply: CardReply, };
export type Card = { "kind": "questions", questions: Array<Question>, } | { "kind": "approval", title: string, what: string, } | { "kind": "secret", name: string, description: string, usage: SecretUsage, 
/**
 * 已经有这个，填了就换掉；原来是这样的
 */
replaces: SecretReplaced | null, } | { "kind": "unlock", title: string, what: string, secrets: Array<Locked>, } | { "kind": "sign", key: string, signer: Identity, title: string, 
/**
 * 签的是什么，从内容本身解出来的
 */
rows: Array<Row>, sealed: PasskeyBox, };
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
export type CardReply = { "kind": "chosen", answers: Array<Array<string>>, } | { "kind": "approved", always: boolean, } | { "kind": "declined", reason: string, } | { "kind": "secret", value: SecretValue, } | { "kind": "unlocked", values: { [key in string]: string }, minutes: number | null, } | { "kind": "signed", at: number, signature: string, };
export type Passkey = { 
/**
 * 绑在哪个域名上
 */
rp: string, credential: string, };
export type PasskeyBox = { 
/**
 * 绑在哪个域名上
 */
rp: string, 
/**
 * 哪把 passkey（base64url）
 */
credential: string, 
/**
 * base64
 */
iv: string, 
/**
 * base64
 */
ciphertext: string, };
export type Locked = { name: string, sealed: PasskeyBox, };
export type SecretLock = { "kind": "server" } | { "kind": "passkey", sealed: PasskeyBox, } | { "kind": "plain", value: string, };
export type SecretValue = { "kind": "server", text: string, algorithm: Algorithm | null, } | { "kind": "passkey", sealed: PasskeyBox, identity: Identity | null, } | { "kind": "plain", text: string, };
export type Algorithm = "ed25519" | "secp256k1";
export type Identity = { algorithm: Algorithm, 
/**
 * ed25519 是公钥的 base58（就是 Solana 地址），secp256k1 是以太坊地址
 */
address: string, };
export type Row = { label: string, value: string, };
export type ScriptGrant = { id: number, agent: Who, skill: string, script: string, args: Array<string>, secrets: Array<string>, 
/**
 * 脚本没改过，还管用
 */
current: boolean, 
/**
 * 什么时候说的，Unix 毫秒
 */
at: number, };
export type SecretLent = { id: string, agent: Who, 
/**
 * Unix 毫秒
 */
until: number, };
export type SecretReplaced = { usage: SecretUsage, 
/**
 * 由用户的 passkey 锁着
 */
locked: boolean, };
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
export type Agent = { id: string, name: string, description: string, team: string | null, 
/**
 * 新会话默认选它，至多一个
 */
default: boolean, 
/**
 * 用的模型 `<服务商>:<模型名>`，没配就是平台默认的
 */
model: string, };
export type Line = { id: string, agent: string, 
/**
 * 归档的 agent 也有名字
 */
agent_name: string, title: string, 
/**
 * 第一条消息从哪来；用户发的、还没有消息的是 null
 */
from: Origin | null, 
/**
 * 建会话时指定的 `<服务商>:<模型名>`；null 是跟着 agent
 */
model: string | null, state: State, 
/**
 * Unix 毫秒
 */
at: number, };
export type Origin = "trigger" | "issue" | "agent" | "job" | "thread" | "wake" | "check" | "cli";
export type Sender = { origin: Origin, 
/**
 * 给模型看的名字，如「触发器 daily」
 */
label: string, };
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
parent: string | null, 
/**
 * 它是为哪个 issue 开的
 */
issue: number | null, size: Size, };
export type Size = { 
/**
 * 压缩后还没回复过是 null
 */
context: number | null, compact_above: number, input: number, output: number, cache_read: number, };
export type Item = { id: number, 
/**
 * Unix 毫秒
 */
at: number, body: ItemBody, };
export type ItemBody = { "kind": "context", text: string, } | { "kind": "mail", from: Sender | null, text: string, files: Array<File>, } | { "kind": "reply", model: string, pieces: Array<Piece>, end: ReplyEnd, } | { "kind": "summary", text: string, } | { "kind": "notice", text: string, };
export type ReplyEnd = "complete" | "cut";
export type Piece = { "kind": "text", text: string, } | { "kind": "call", name: string, args: string, progress: CallProgress, };
export type CallProgress = { "kind": "waiting" } | { "kind": "asking_user", card: Card, 
/**
 * 答复时带上，见 [`AnswerCard`]
 */
mark: string, } | { "kind": "asking_thread", session: string, agent: string, name: string, } | { "kind": "acting" } | { "kind": "done", text: string, ending: Ending, files: Array<File>, };
export type Ending = "done" | "refused" | "interrupted" | "declined";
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
body: string | null, files: Array<File>, 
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
export type IssueAction = { "kind": "comment", text: string, files: Array<Attached>, } | { "kind": "edit" } & IssueEdit | { "kind": "approve" } | { "kind": "send_back", reason: string, } | { "kind": "start" } | { "kind": "stop", status: Status, message: string | null, } | { "kind": "replace_session", session: string, } | { "kind": "delete" };
export type IssueEdit = { title?: string, description?: string, status?: Status, priority?: Priority, owner?: string, assignee?: AssignTo, upstream?: Array<number>, };
export type Trigger = { id: string, name: string, agent: Who, prompt: string, how: How, phase: Phase, 
/**
 * 上一次开的会话还没做完：定时的到点跳过，一次性的等它，常驻流的事件攒着
 */
held: boolean, last_session: string | null, 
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
owner: Who | null, enabled: boolean, transport: McpTransport, 
/**
 * 有没有 OAuth 登录过，所有 agent 共用这份登录
 */
logged_in: boolean, };
export type NewMcpServer = { name: string, 
/**
 * agent 编号；null 是平台的
 */
owner: string | null, enabled: boolean, transport: McpTransport, };
export type McpAction = { "kind": "edit" } & McpEdit | { "kind": "delete" } | { "kind": "logout" };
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
export type McpLogin = { url: string, };
export type Access = { usable: Array<Usable>, 
/**
 * 有规则禁止的
 */
denied: Array<Denied>, };
export type Usable = { item: AccessItem, via: Via, reach: Reach, };
export type Denied = { item: AccessItem, by: RuleSource, };
export type AccessItem = { kind: AccessKind, name: string, };
export type AccessKind = "tool" | "skill" | "secret" | "memory" | "mcp";
export type Via = { "kind": "owner" } | { "kind": "everyone" } | { "kind": "rule" } & RuleSource | { "kind": "admin" };
export type Reach = "use" | "write" | "both";
export type RuleSource = { 
/**
 * 哪个角色的；没有就是它自己额外的
 */
role: string | null, rule: string, };
export type AccessUser = { agent: Who, via: Via, reach: Reach, };
export type AgentSummary = { id: string, name: string, description: string, team: string | null, archived: boolean, 
/**
 * 新会话默认选它
 */
default: boolean, 
/**
 * 用的模型 `<服务商>:<模型名>`，没配就是平台默认的
 */
model: string, };
export type AgentDetail = { summary: AgentSummary, 
/**
 * 没有就用默认的
 */
model: string | null, 
/**
 * 工作目录在哪个客户端上；没有就是已经移除了
 */
client: string | null, workspace: string, 
/**
 * base 之外的
 */
roles: Array<string>, 
/**
 * 自己额外的规则
 */
allow: Array<string>, deny: Array<string>, 
/**
 * 配置是哪一版，改的时候带上
 */
version: string, 
/**
 * 最终能用什么
 */
access: Access, };
export type AgentChoices = { clients: Array<string>, 
/**
 * base 之外的
 */
roles: Array<string>, default_model: string, 
/**
 * 规则可以指着的全部工具和资源
 */
items: Array<AccessItem>, };
export type NewAgent = { 
/**
 * 名字，唯一（不分大小写），不能叫 user
 */
name: string, 
/**
 * 它是干什么的；它自己看得到，别的 agent 按它决定把活交给谁
 */
description: string, 
/**
 * `<服务商>:<模型>`；省略就用默认模型
 */
model: string | null, 
/**
 * 分组，如同一批做同类事的 agent
 */
team: string | null, 
/**
 * 工作目录在哪个客户端上；省略就和你的在同一个
 */
client: string | null, 
/**
 * 工作目录，绝对路径或 `~/` 开头；省略就新建一个
 */
workspace: string | null, 
/**
 * base 之外的角色（get_agent 列出全部角色）
 */
roles: Array<string>, 
/**
 * 额外允许的规则 `动作:种类:名字`，如 `use:skill:relay-host`、`use:secret:RELAY_*`
 */
allow: Array<string>, 
/**
 * 禁止的规则，优先于一切允许，如 `use:tool:run_shell`
 */
deny: Array<string>, };
export type AccessDraft = { 
/**
 * 改哪个 agent；新建的没有
 */
agent: string | null, roles: Array<string>, allow: Array<string>, deny: Array<string>, };
export type AgentAction = { "kind": "edit", 
/**
 * 看着哪一版改的
 */
version: string, change: AgentEdit, } | { "kind": "archive", archived: boolean, } | { "kind": "default", default: boolean, } | { "kind": "delete" };
export type AgentEdit = { name?: string, description?: string, 
/**
 * `<服务商>:<模型>`；空的表示用默认模型
 */
model?: string, 
/**
 * 空的表示不分组
 */
team?: string, 
/**
 * 工作目录在哪个客户端上（名字）。空闲时才能换工作目录，里面的文件不会跟着搬
 */
client?: string, workspace?: string, 
/**
 * base 之外的全部角色
 */
roles?: Array<string>, allow?: Array<string>, deny?: Array<string>, };
export type RoleDetail = { name: string, description: string, allow: Array<string>, deny: Array<string>, 
/**
 * 是哪一版，改的时候带上
 */
version: string, 
/**
 * 内置的不能删
 */
builtin: boolean, 
/**
 * 有这个角色的 agent；base 人人都有，不列
 */
users: Array<Who>, 
/**
 * 它给了什么
 */
access: Access, };
export type NewRole = { name: string, description: string, allow: Array<string>, deny: Array<string>, };
export type RoleAction = { "kind": "edit", 
/**
 * 看着哪一版改的
 */
version: string, change: RoleEdit, } | { "kind": "delete" };
export type RoleEdit = { description?: string, allow?: Array<string>, deny?: Array<string>, };
export type Resources = { 
/**
 * 共享的在前，然后是各个 agent 私有的
 */
memories: Array<Memory>, skills: Array<Skill>, secrets: Array<SecretAbout>, 
/**
 * 一块记忆最多多少字
 */
max_memory: number, };
export type Memory = { 
/**
 * 读写时指着它：`memory/<名字>` 或 `memory/@<agent 编号>`
 */
at: string, 
/**
 * 私有的是哪个 agent 的
 */
owner: Who | null, 
/**
 * 共享的叫什么
 */
name: string | null, 
/**
 * 一直在、不能删
 */
permanent: boolean, 
/**
 * 多少字
 */
length: number, users: Array<AccessUser>, };
export type Skill = { name: string, 
/**
 * 什么时候该用它
 */
description: string, 
/**
 * 没有就是平台的
 */
owner: Who | null, users: Array<AccessUser>, };
export type SkillDetail = { skill: Skill, files: Array<SkillFile>, grants: Array<ScriptGrant>, };
export type SkillFile = { path: string, size: number, 
/**
 * 覆盖它时要给
 */
version: string, 
/**
 * 能当文字看和改
 */
text: boolean, };
export type SecretAbout = { name: string, description: string, usage: SecretUsage, lock: SecretLock, 
/**
 * 密钥对的公开身份
 */
identity: Identity | null, 
/**
 * 它给人看的写法
 */
rows: Array<Row>, 
/**
 * 没有就是平台的
 */
owner: Who | null, users: Array<AccessUser>, 
/**
 * 用户准许了谁在一段时间里随时用它
 */
lent: Array<SecretLent>, };
export type SecretUsage = "shell" | "scripts" | "sign";
export type ResourceText = { 
/**
 * 不是文本就没有
 */
text: string | null, version: string, };
export type ResourceAction = { "kind": "write", 
/**
 * `memory/<名字>`、`memory/@<agent 编号>` 或 `skill/<名字>/<文件>`
 */
at: string, text: string, 
/**
 * 看着哪一版改的；新建就没有
 */
version: string | null, 
/**
 * 要是新建 skill，归哪个 agent；没有就是平台的
 */
owner: string | null, } | { "kind": "delete", at: string, } | { "kind": "give_skill", skill: string, owner: string | null, } | { "kind": "revoke_grant", id: number, };
export type NewSecret = { name: string, description: string, usage: SecretUsage, value: SecretValue, 
/**
 * 没有就是平台的
 */
owner: string | null, };
export type SecretAction = { "kind": "set", usage: SecretUsage, value: SecretValue, } | { "kind": "lend", agent: string, 
/**
 * 解开的是哪一份密文
 */
sealed: PasskeyBox, value: string, minutes: number, } | { "kind": "take_back", id: string, } | { "kind": "edit" } & SecretEdit | { "kind": "give", owner: string | null, } | { "kind": "delete" };
export type SecretEdit = { description?: string, usage?: SecretUsage, };
export type Folder = { 
/**
 * 目录在前，各按名字
 */
entries: Array<FolderEntry>, 
/**
 * 太多了，还有多少没列
 */
omitted: number, };
export type FolderEntry = { name: string, kind: FolderEntryKind, 
/**
 * Unix 毫秒
 */
modified: number | null, };
export type FolderEntryKind = { "kind": "dir" } | { "kind": "file", size: number, } | { "kind": "other" };
export type AgentSites = { agent: Who, 
/**
 * 最近改过的在前
 */
sites: Array<Site>, 
/**
 * 为什么现在看不到它有哪些
 */
error: string | null, };
export type Site = { name: string, 
/**
 * Unix 毫秒
 */
modified: number | null, };
export type SiteShare = { agent: string, site: string, lasts: SiteLasts, };
export type SiteLasts = "hour" | "day" | "month" | "forever";
export type SiteLink = { 
/**
 * 从 `/` 开始，前面接上本站的地址
 */
url: string, };
export type ClientMachine = { id: string, name: string, online: boolean, 
/**
 * 什么系统；没连上过就不知道
 */
system: string | null, 
/**
 * 最近一次连上的时间，Unix 毫秒；没连上过就没有
 */
connected_at: number | null, 
/**
 * 工作目录在这里的 agent
 */
agents: Array<Who>, };
export type NewClient = { name: string, };
export type ClientToken = { 
/**
 * 只在这里出现一次，库里只存哈希
 */
token: string, };
