package muliao.board

import muliao.contract.*
import zio.json.*

/** 谁做的。时间线按它记，同时记下发生在哪个会话（agent 经工具做的、平台记下的会话失败）。 */
enum Actor:
  case User
  /** 平台自己记的（会话失败、投递失败、agent 删除后置空） */
  case System(session: Option[SessionId])
  case Agent(id: AgentId, session: Option[SessionId])

  def agent: Option[AgentId] = this match
    case Agent(id, _) => Some(id)
    case _            => None

  /** 发生在哪个会话。 */
  def where: Option[SessionId] = this match
    case Agent(_, s) => s
    case System(s)   => s
    case User        => None

object Actor:
  /** 库里的写法：`user`、`system` 或 agent 编号（会话另存一列）。 */
  def encode(a: Actor): String = a match
    case User         => "user"
    case System(_)    => "system"
    case Agent(id, _) => id.value

  def decode(s: String, session: Option[SessionId]): Actor = s match
    case "user"   => User
    case "system" => System(session)
    case id       => Agent(AgentId.wrap(id), session)

/** 一次改动的发起方：谁，以及是不是在某个 issue 的专属会话里做的（`inIssue`）。agent 在处理这个 issue 的会话里自己做的改动不投回给它。 */
final case class By(actor: Actor, inIssue: Option[IssueId] = None):
  /** 这是 `agent` 在处理 `issue` 的会话里做的。 */
  def isOwnWork(agent: AgentId, issue: IssueId): Boolean = actor.agent.contains(agent) && inIssue.contains(issue)

object By:
  val user: By   = By(Actor.User)
  val system: By = By(Actor.System(None))

/** 时间线上的一条动态。字段改动每个字段一条。附件（附件库里的编号）挂在建 issue 与评论这两种动态上，随它们投给 agent。 */
enum Activity derives JsonCodec:
  case Created(files: List[FileId] = Nil)
  case Commented(text: String, files: List[FileId] = Nil)
  /** agent 把 issue 交给用户，连同要他做什么（就是推给用户的通知正文）。执行者就是交接的 agent，用户的话回到它（[[Rules.returnTo]]）。 */
  case HandedOver(note: String)
  case StatusChanged(from: IssueStatus, to: IssueStatus)
  case AssigneeChanged(from: Option[Assignee], to: Option[Assignee])
  case PriorityChanged(from: Priority, to: Priority)
  case TitleChanged(from: String, to: String)
  case DescriptionChanged
  case OwnerChanged(from: Option[AgentId], to: Option[AgentId])
  case DependsChanged(from: List[IssueId], to: List[IssueId])
  /** 上游的状态变了（结束、或结束后又重开） */
  case UpstreamChanged(upstream: IssueId, from: IssueStatus, to: IssueStatus)
  /** 上游被删除，对它的依赖随之去掉 */
  case UpstreamDeleted(upstream: IssueId)
  /** 用户审核通过 */
  case Approved
  /** 用户打回，理由 */
  case SentBack(reason: String)
  /** 用户手动「开始」（已在做时就是重新投一次） */
  case Started
  /** 叫停了处理它的会话；留言另记一条评论 */
  case Stopped
  /** 换新会话接手：`agent` 处理它的会话 `replaced` 被换下（保留可查），之后的动态投进新开的会话 */
  case SessionReplaced(agent: AgentId, replaced: SessionId)
  /** issue 会话最终失败（不自动重投） */
  case SessionFailed(error: String)
  /** 投不进 agent 的 issue 会话（如 agent 已归档） */
  case DeliveryFailed(agent: AgentId, reason: String)

  /** 这条动态带的附件。 */
  def attached: List[FileId] = this match
    case Created(fs)      => fs
    case Commented(_, fs) => fs
    case _                => Nil

/** 时间线的一条：何时、谁、做了什么。 */
final case class IssueEvent(id: Long, issue: IssueId, at: Long, actor: Actor, activity: Activity)

/** 一个 issue 的当前状态（不含时间线）。 */
final case class Issue(
    id: IssueId,
    title: String,
    description: String,
    status: IssueStatus,
    priority: Priority,
    owner: Option[AgentId],
    assignee: Option[Assignee],
    dependsOn: List[IssueId],
    createdBy: Actor,
    createdAt: Long,
    updatedAt: Long
):
  def assignedAgent: Option[AgentId] = assignee.flatMap(_.agent)

/** 依赖的上游：已有的 issue，或同一批里另一项的键。 */
enum Upstream:
  case Existing(id: IssueId)
  case Key(key: String)

/** 要新建的一项（一批里可以互相依赖）。名字都已解析成编号。 */
final case class Draft(
    key: Option[String],
    title: String,
    owner: AgentId,
    description: String = "",
    status: IssueStatus = IssueStatus.Backlog,
    priority: Priority = Priority.Unset,
    assignee: Option[Assignee] = None,
    dependsOn: List[Upstream] = Nil,
    files: List[FileId] = Nil
)

/** 改一个 issue：只改给出的字段。`assignee = Some(None)` 是去掉指派。`dependsOn` 是完整的新列表。 */
final case class Patch(
    title: Option[String] = None,
    description: Option[String] = None,
    status: Option[IssueStatus] = None,
    priority: Option[Priority] = None,
    owner: Option[AgentId] = None,
    assignee: Option[Option[Assignee]] = None,
    dependsOn: Option[List[IssueId]] = None
)

/** 一个 issue 现在由谁处理，从状态、指派、上游推出来（见 [[Rules.handling]]）。只有 [[Worked]] 有 agent 在处理、收得到动态。 */
enum Handling:
  /** 已结束（done、cancelled），不管指派给谁 */
  case Closed(status: IssueStatus)
  /** in_progress、指派给 agent、上游都已结束 */
  case Worked(agent: AgentId)
  /** in_progress、指派给 agent，在等这些还没结束的上游（编号与现在的状态） */
  case Waiting(agent: AgentId, upstream: List[(IssueId, IssueStatus)])
  /** 没结束、指派给 agent，但不是 in_progress */
  case Parked(agent: AgentId, status: IssueStatus)
  /** 没结束、指派给用户 */
  case WithUser
  /** 没结束、没指派 */
  case Unassigned

  def worker: Option[AgentId] = this match
    case Worked(a) => Some(a)
    case _         => None

  /** 指派的 agent（在处理、等上游、不在 in_progress 都算）。 */
  def assigned: Option[AgentId] = this match
    case Worked(a)     => Some(a)
    case Waiting(a, _) => Some(a)
    case Parked(a, _)  => Some(a)
    case _             => None

/** 投给一个 agent 的结果。 */
enum Delivery:
  case Delivered
  /** 投不进它的 issue 会话（如 agent 已归档），原因 */
  case Failed(why: String)

/** 一次改动后一个 issue 的去向：由谁处理；`sent`：这次在它上面记了动态时投给了谁、各自的结果（None：这次在它上面没记动态）。 */
final case class Reach(issue: IssueId, handling: Handling, sent: Option[List[(AgentId, Delivery)]]):
  def agents: Set[AgentId] = (handling.assigned.toList ++ sent.toList.flatten.map(_._1)).toSet

/** 一次改动的后果（平台顺带做的事）：本 issue 的去向（`reach.sent` 为 None 即什么都没改）、是否通知了用户（这次有交接）、
  * 状态变了时各下游的去向。
  */
final case class Aftermath(reach: Reach, notifiedUser: Boolean, downstream: List[Reach]):
  def agents: Set[AgentId] = (reach :: downstream).flatMap(_.agents).toSet

/** 叫停的后果：停下了哪些会话（含开出的 thread；空：没有在跑的），以及改状态的后果。 */
final case class Halted(stopped: List[SessionId], aftermath: Aftermath)

/** 列表筛选。 */
final case class Filter(statuses: Set[IssueStatus] = Set.empty, assignee: Option[Assignee] = None, owner: Option[AgentId] = None):
  def accepts(i: Issue): Boolean =
    (statuses.isEmpty || statuses(i.status)) && assignee.forall(a => i.assignee.contains(a)) && owner.forall(o => i.owner.contains(o))

/** 叫停：停掉处理它的会话后改成 `status`，`message` 记成评论并投给指派的 agent（让它收尾或改方向）。
  * 只能由 [[Halt.make]] 造出：停下不是做完，不能交审或完成；改成 in_progress 是改方向，必须留言。
  */
final case class Halt private (status: IssueStatus, message: Option[String])

object Halt:
  def make(status: IssueStatus, message: Option[String]): Either[String, Halt] =
    val m = message.map(_.trim).filter(_.nonEmpty)
    status match
      case IssueStatus.Backlog | IssueStatus.Blocked | IssueStatus.Cancelled => Right(Halt(status, m))
      case IssueStatus.InProgress =>
        m.toRight("改成 in_progress 是改方向，要给留言（message）说清接下来做什么").map(_ => Halt(status, m))
      case s => Left(s"叫停后不能改成 ${s.label}：停下不是做完，只能是 backlog / blocked / cancelled / in_progress（改方向，要留言）")

/** 一个 issue 在一段时间里的动态（活动回顾用），文字已按 [[Render]] 写好。
  * 状态、指派的改动各压成一条变化路径（如 backlog → in_progress → in_review），其余动态逐条在 `events`（用户亲手改的状态、指派也逐条留着）；`count` 是全部动态条数，`first` / `last` 最早、最晚一条的时刻。
  */
final case class IssueActivity(
    issue: IssueId,
    title: String,
    count: Int,
    first: Long,
    last: Long,
    statuses: List[IssueStatus],
    assignees: List[String],
    events: List[IssueActivity.Event]
)

object IssueActivity:
  /** 一条动态：谁、做了什么、正文（评论、打回理由、错误）。 */
  final case class Event(at: Long, actor: Actor, who: String, text: String, body: Option[String])

  /** 一串改动接成的变化路径：每条的「从」「到」都排进去、前后相同的并掉（中间被筛掉的改动也不会画成跳过）；没有改动是空。 */
  def path[A](changes: List[(A, A)]): List[A] =
    changes.flatMap((f, t) => List(f, t)).foldRight(List.empty[A])((a, acc) => if acc.headOption.contains(a) then acc else a :: acc)
