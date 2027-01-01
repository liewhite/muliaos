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
export type Agent = { id: string, name: string, description: string, team: string | null, 
/**
 * 新会话默认选它，至多一个
 */
default: boolean, };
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
export type Access = { usable: Array<Usable>, 
/**
 * 有规则禁止的
 */
denied: Array<Denied>, };
export type Usable = { item: AccessItem, via: Via, reach: Reach, };
export type Denied = { item: AccessItem, by: RuleSource, };
export type AccessItem = { kind: AccessKind, name: string, };
export type AccessKind = "tool" | "skill" | "secret" | "memory";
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
default: boolean, };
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
 * 最终能用什么
 */
access: Access, };
export type AgentChoices = { clients: Array<string>, 
/**
 * base 之外的
 */
roles: Array<string>, providers: Array<string>, default_model: string, 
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
export type AgentAction = { "kind": "edit" } & AgentEdit | { "kind": "archive", archived: boolean, } | { "kind": "default", default: boolean, } | { "kind": "delete" };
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
export type RoleAction = { "kind": "edit" } & RoleEdit | { "kind": "delete" };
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
export type SkillDetail = { skill: Skill, files: Array<SkillFile>, };
export type SkillFile = { path: string, size: number, 
/**
 * 覆盖它时要给
 */
version: string, 
/**
 * 能当文字看和改
 */
text: boolean, };
export type SecretAbout = { name: string, description: string, usage: SecretUsage, 
/**
 * 没有就是平台的
 */
owner: Who | null, users: Array<AccessUser>, };
export type SecretUsage = "shell" | "scripts";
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
owner: string | null, } | { "kind": "delete", at: string, } | { "kind": "give_skill", skill: string, owner: string | null, };
export type NewSecret = { name: string, description: string, usage: SecretUsage, value: string, 
/**
 * 没有就是平台的
 */
owner: string | null, };
export type SecretAction = { "kind": "set", value: string, } | { "kind": "edit" } & SecretEdit | { "kind": "give", owner: string | null, } | { "kind": "delete" };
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
