package muliao.contract

import sttp.model.StatusCode
import sttp.tapir.*
import sttp.tapir.json.zio.*
import zio.json.*

// ---- agent ----

/** agent 的生命周期状态。 */
enum AgentState(val label: String) extends Labeled:
  /** 正常接活 */
  case Active   extends AgentState("active")
  /** 停用但保留全部数据，不接新工作 */
  case Archived extends AgentState("archived")
  /** 正在建（建到一半服务重启的，启动时按删除收拾掉） */
  case Creating extends AgentState("creating")
  /** 正在删除（服务重启后接着删） */
  case Deleting extends AgentState("deleting")
  /** 已删除：只留编号与名字，供用量和工作历史显示 */
  case Deleted  extends AgentState("deleted")

  /** 还存在（建好了、没删、没在删）。 */
  def live: Boolean = this match
    case Active | Archived             => true
    case Creating | Deleting | Deleted => false

  /** access.toml 里可以有它的段：现存的，加上正在建的（建的时候就要写进角色）。 */
  def grantable: Boolean = this match
    case Active | Archived | Creating => true
    case Deleting | Deleted           => false

object AgentState extends Labels[AgentState]("agent 状态", AgentState.values)

/** agent 列表里的一行（只列还存在的：`state` 是 active 或 archived）。 */
final case class AgentSummary(
    id: AgentId,
    name: AgentName,
    description: Option[String],
    group: Option[String],
    model: Option[String],
    state: AgentState,
    isDefault: Boolean,
    /** 头像文件的版本（文件一换就变，拼进 [[ResourcesApi.agentAvatar]] 的地址当缓存键）；没放头像为 None */
    avatar: Option[String]
) derives JsonCodec, Schema

/** 权限规则能指到的资源种类。 */
enum AssetKind(val label: String) extends Labeled:
  case Tool   extends AssetKind("tool")
  case Skill  extends AssetKind("skill")
  case Mcp    extends AssetKind("mcp")
  case Secret extends AssetKind("secret")
  case Memory extends AssetKind("memory")

object AssetKind extends Labels[AssetKind]("资源种类", AssetKind.values)

/** 一项能用的工具或资源。`item` 形如 `skill:x`（工具就是工具名）；`use`/`write` 是凭哪条规则（没有写权限时 write 为空）。 */
final case class GrantView(item: String, kind: AssetKind, name: String, owner: Option[String], use: String, write: Option[String])
    derives JsonCodec, Schema

/** 没加载的资源文件。 */
final case class ProblemView(path: String, reason: String, owner: Option[String]) derives JsonCodec, Schema

final case class AgentDetail(
    summary: AgentSummary,
    roles: List[RoleName],
    allow: List[String],
    deny: List[String],
    tools: List[GrantView],
    assets: List[GrantView],
    writablePaths: List[String],
    workspace: String,
    assetsDir: String,
    problems: List[ProblemView],
    /** agent.toml 加载不了时的原因 */
    profileError: Option[String],
    /** access.toml 写坏了（沿用上一份）时的原因 */
    accessBroken: Option[String]
) derives JsonCodec, Schema

final case class AgentCreate(
    name: String,
    description: String,
    model: Option[String] = None,
    group: Option[String] = None,
    roles: List[RoleName] = Nil,
    allow: List[String] = Nil,
    deny: List[String] = Nil
) derives JsonCodec, Schema

/** 只改给出的字段。`group` 给空串表示去掉分组。 */
final case class AgentUpdate(
    name: Option[String] = None,
    description: Option[String] = None,
    model: Option[String] = None,
    group: Option[String] = None,
    roles: Option[List[RoleName]] = None,
    allow: Option[List[String]] = None,
    deny: Option[List[String]] = None,
    archived: Option[Boolean] = None,
    isDefault: Option[Boolean] = None
) derives JsonCodec, Schema

/** 新建或修改前预览最终权限。`agent` 给出时按这个 agent 算「自己的资源」。 */
final case class PreviewRequest(agent: Option[AgentId] = None, roles: List[RoleName] = Nil, allow: List[String] = Nil, deny: List[String] = Nil)
    derives JsonCodec, Schema

final case class PreviewResult(tools: List[GrantView], assets: List[GrantView], writablePaths: List[String]) derives JsonCodec, Schema

final case class AgentDefaults(model: String) derives JsonCodec, Schema

// ---- 角色 ----

final case class RoleView(name: RoleName, builtin: Boolean, description: String, allow: List[String], deny: List[String], members: List[AgentName])
    derives JsonCodec, Schema

final case class RoleWrite(description: String, allow: List[String] = Nil, deny: List[String] = Nil) derives JsonCodec, Schema

final case class RuleCheck(rule: String, error: Option[String], matches: List[String]) derives JsonCodec, Schema

final case class RulesRequest(rules: List[String]) derives JsonCodec, Schema

// ---- AI 资源 ----

/** 资源目录里一项的种类。 */
enum AssetItemKind(val label: String) extends Labeled:
  case Memory extends AssetItemKind("memory")
  case Skill  extends AssetItemKind("skill")
  case Mcp    extends AssetItemKind("mcp")
  case Secret extends AssetItemKind("secret")
  /** agent.toml */
  case Agent  extends AssetItemKind("agent")
  /** access.toml */
  case Access extends AssetItemKind("access")

  /** 是能删、能转移归属的资源时，它在权限规则里的种类（配置文件不是）。 */
  def asset: Option[AssetKind] = this match
    case Memory        => Some(AssetKind.Memory)
    case Skill         => Some(AssetKind.Skill)
    case Mcp           => Some(AssetKind.Mcp)
    case Secret        => Some(AssetKind.Secret)
    case Agent | Access => None

object AssetItemKind extends Labels[AssetItemKind]("资源项种类", AssetItemKind.values)

/** 一项资源。`owner`：platform 或 agent 名；`path` 相对资源目录。 */
final case class AssetItem(
    kind: AssetItemKind,
    name: String,
    owner: String,
    path: String,
    usedBy: List[AgentName],
    description: Option[String],
    enabled: Option[Boolean],
    /** secret：谁能解开、内容与能否取明文 */
    secret: Option[SecretView] = None
) derives JsonCodec, Schema

/** 一个 secret 的三个维度：怎么保存（服务端主密钥加密、用户的 passkey 加密，或明文）、内容与能否取明文。加密的不含值；明文保存的带值，
  * 界面直接显示（#1093）。JSON 里 `kind` 是分支名。
  */
@jsonDiscriminator("kind")
enum SecretView derives JsonCodec:
  case Server(override val content: SecretContent)
  case Passkey(override val content: SecretContent)
  case Plain(value: String, scope: RevealScope)

  def content: SecretContent = this match
    case Server(c)   => c
    case Passkey(c)  => c
    case Plain(_, s) => SecretContent.Opaque(s)

object SecretView:
  given Schema[SecretView] =
    given sttp.tapir.generic.Configuration = sttp.tapir.generic.Configuration.default.withDiscriminator("kind")
    Schema.derived

final case class AssetIndex(root: String, items: List[AssetItem], problems: List[ProblemView], accessBroken: Option[String]) derives JsonCodec, Schema

/** 一个资源文件的内容与指纹（保存时带回指纹，期间被别人改了就冲突）。`path` 相对资源目录。 */
final case class AssetFile(path: String, content: String, fingerprint: Option[String]) derives JsonCodec, Schema

final case class AssetFileWrite(path: String, content: String, fingerprint: Option[String]) derives JsonCodec, Schema

final case class SkillFiles(name: SkillName, owner: String, files: List[String]) derives JsonCodec, Schema

/** 设 secret：设值（连同保存方式、内容与能否取明文；`owner` 只在新建时有用，缺省归平台；`description` 空的沿用原来的），
  * 或不动值只改说明与明文范围。JSON 里 `kind` 是分支名。
  */
@jsonDiscriminator("kind")
enum SecretWrite derives JsonCodec:
  case Value(value: SecretValue, description: Option[String] = None, owner: Option[String] = None)
  case Settings(description: Option[String] = None, scope: Option[RevealScope] = None)

object SecretWrite:
  given Schema[SecretWrite] =
    given sttp.tapir.generic.Configuration = sttp.tapir.generic.Configuration.default.withDiscriminator("kind")
    Schema.derived

final case class AssetTransfer(to: String) derives JsonCodec, Schema

object ResourcesApi:
  private val agents = Api.secure.in("agents")
  private val roles  = Api.secure.in("roles")
  private val assets = Api.secure.in("assets")

  // agent.toml（模型、分组）改了只广播 assets，所以 agent 与角色的读接口也跟着 assets。
  val listAgents = agents.get.out(jsonBody[List[AgentSummary]]).name("listAgents").refreshedBy(Topic.Agents, Topic.Assets).description("现存的 agent（含归档的）。")

  // 地址里的 v 是 AgentSummary.avatar：文件换了地址就变，所以同一地址可以一直缓存
  val agentAvatar: Endpoint[Option[String], (AgentId, Option[String]), ApiError, FileOut, Any] =
    agents.get
      .in(path[AgentId]("id") / "avatar")
      .in(query[Option[String]]("v"))
      .out(FileOut.output)
      .out(header("Cache-Control", "private, max-age=31536000, immutable"))
      .name("agentAvatar")
      .description("agent 的头像图片（资源目录里的 <agent>/avatar.*）；没放头像是 404。")

  val createAgent =
    agents.post.in(jsonBody[AgentCreate]).out(statusCode(StatusCode.Created)).out(jsonBody[AgentDetail]).name("createAgent")

  val getAgent = agents.get.in(path[AgentId]("id")).out(jsonBody[AgentDetail]).name("getAgent").refreshedBy(Topic.Agents, Topic.Assets)

  val updateAgent =
    agents.patch.in(path[AgentId]("id")).in(jsonBody[AgentUpdate]).out(jsonBody[AgentDetail]).name("updateAgent")
      .description("只改给出的字段：改名、归档/取消归档（要空闲）、设为默认、配置、角色与规则。")

  val deleteAgent =
    agents.delete.in(path[AgentId]("id")).out(statusCode(StatusCode.NoContent)).name("deleteAgent")
      .description("不可撤销；它忙时拒绝（Conflict）。")

  val previewAgent =
    Api.secure.post.in("agents-preview").in(jsonBody[PreviewRequest]).out(jsonBody[PreviewResult]).name("previewAgent")

  val agentDefaults = Api.secure.get.in("agent-defaults").out(jsonBody[AgentDefaults]).name("agentDefaults")

  val listRoles = roles.get.out(jsonBody[List[RoleView]]).name("listRoles").refreshedBy(Topic.Agents, Topic.Assets)

  val putRole =
    roles.put.in(path[RoleName]("name")).in(jsonBody[RoleWrite]).out(jsonBody[RoleView]).name("putRole")
      .description("建或改角色；内置角色（base、admin）只能改说明和额外规则。新规则至少要匹配一个现有的工具或资源。")

  val deleteRole =
    roles.delete.in(path[RoleName]("name")).out(statusCode(StatusCode.NoContent)).name("deleteRole")
      .description("内置角色不能删；删掉的角色也从各 agent 身上去掉。")

  val checkRules =
    Api.secure.post.in("rules-check").in(jsonBody[RulesRequest]).out(jsonBody[List[RuleCheck]]).name("checkRules")
      .description("逐条解析规则并列出它匹配到的工具与资源。")

  val listAssets = assets.get.out(jsonBody[AssetIndex]).name("listAssets").refreshedBy(Topic.Assets, Topic.Agents)

  val readAssetFile =
    assets.get.in("file").in(query[String]("path")).out(jsonBody[AssetFile]).name("readAssetFile").refreshedBy(Topic.Assets)

  val writeAssetFile =
    assets.put.in("file").in(jsonBody[AssetFileWrite]).out(jsonBody[AssetFile]).name("writeAssetFile")
      .description("写资源文件：先校验格式与位置；带回读到的指纹，期间被改过就 Conflict。")

  val skillFiles = assets.get.in("skills" / path[SkillName]("name") / "files").out(jsonBody[SkillFiles]).name("skillFiles")

  val putSecret =
    assets.put.in("secrets" / path[String]("key")).in(jsonBody[SecretWrite]).out(statusCode(StatusCode.NoContent)).name("putSecret")

  val transferAsset =
    assets.post.in(path[AssetKind]("kind") / path[String]("name") / "transfer").in(jsonBody[AssetTransfer])
      .out(statusCode(StatusCode.NoContent)).name("transferAsset")
      .description("转移归属：把 skill、MCP 或 secret 挪到另一主人（platform 或 agent 名）的目录。")

  val deleteAsset =
    assets.delete.in(path[AssetKind]("kind") / path[String]("name")).out(statusCode(StatusCode.NoContent)).name("deleteAsset")
      .description("删除 skill、MCP、secret 或共享记忆（全局记忆不能删）。")

  val all = List(
    listAgents, agentAvatar, createAgent, getAgent, updateAgent, deleteAgent, previewAgent, agentDefaults,
    listRoles, putRole, deleteRole, checkRules,
    listAssets, readAssetFile, writeAssetFile, skillFiles, putSecret, transferAsset, deleteAsset
  )
