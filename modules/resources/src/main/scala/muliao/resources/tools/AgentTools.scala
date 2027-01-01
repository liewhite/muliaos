package muliao.resources.tools

import muliao.contract.{AssetKind, RoleName, SecretContent}
import muliao.platform.AppError
import muliao.resources.*
import muliao.resources.access.BuiltinRole
import muliao.contract.AgentState
import muliao.resources.agents.{AgentRecord, Agents, NewAgent}
import muliao.resources.tree.{AssetPath, Owner}
import muliao.resources.vault.{NewStorage, SecretInput, SshKeys, Vault}
import muliao.toolkit.*
import zio.*
import zio.json.*
import zio.schema.{DeriveSchema, Schema}
import zio.schema.annotation.{description, fieldName}

/** 本领域给 agent 的工具：list_agents、get_agent、create_agent、delete_agent、vault_set、ssh_certificate，以及 sign（[[SignTool]]）。 */
object AgentTools:

  final case class NoArgs()
  given Schema[NoArgs] = DeriveSchema.gen[NoArgs]

  final case class AgentRef(@description("agent 名") agent: String)
  given Schema[AgentRef] = DeriveSchema.gen[AgentRef]

  @description("新建一个长期存在的 agent")
  final case class CreateAgent(
      @description("显示名，唯一（不分大小写），不能叫 user") name: String,
      @description("它是干什么的；它自己看得到，别的 agent 按它决定把活交给谁") description: String,
      @description("`<服务商>:<模型>`；省略用默认模型。写错（服务商或模型名不对）不建，报错并给出全部服务商里名字相近的完整写法") model: Option[String] = None,
      @description("分组，如同一批做同类事的 agent") group: Option[String] = None,
      @description("base 之外的角色（get_agent 列出全部角色）") roles: List[RoleName] = Nil,
      @description("额外允许的规则 `动作:种类:名字`，如 `use:skill:relay-host`、`use:secret:RELAY_*`、`write:path:~/projects/x`") allow: List[String] = Nil,
      @description("禁止的规则，优先于一切允许，如 `use:tool:trigger_*`") deny: List[String] = Nil
  )
  given Schema[CreateAgent] = DeriveSchema.gen[CreateAgent]

  @description("保存一个 secret（缺省加密）")
  final case class VaultSet(
      @description("名字，如 `SLACK_TOKEN`：大写字母开头，大写字母、数字、下划线") key: String,
      @sensitive @description("值") value: String,
      @description("是什么、哪个账户或服务、和谁配对") description: String = "",
      @description("明文给谁：`shell` 任意命令；`scripts` 只能经 skill 脚本（skill_run）和 MCP 使用，不能注入自写命令。省略时新 secret 为 shell，已有的不变")
      usage: Option[muliao.contract.RevealScope] = None,
      @description("true：新建的明文保存（文件里写原值，任何 agent read_file 都读得到），只用于地址、账户名这类不保密的配置，口令、token、私钥不用。只在新建时生效，改已有的沿用原来的保存方式")
      plain: Boolean = false
  )
  given Schema[VaultSet] = DeriveSchema.gen[VaultSet]

  @description("签一张 SSH 证书")
  final case class SshCertificate(
      @description("能登录的「账户@主机」，主机写服务器 principals 文件里认的名字，如 `admin@relay`；一张证书可以写几台") logins: List[String],
      @description("有效期（分钟，从用户批准时算起）") minutes: Int = 30,
      @fieldName("source_address") @description("只许从这些地址用（CIDR，逗号分隔），如 `203.0.113.7/32`；不给不限") sourceAddress: Option[String] = None,
      @description("SSH CA：一个 ed25519 密钥对类的 secret") ca: String = "SSH_CA"
  )
  given Schema[SshCertificate] = DeriveSchema.gen[SshCertificate]

  /** 「账户@主机」：两边都不能空，不带空白与逗号。 */
  private val Login = "^[A-Za-z0-9._-]+@[A-Za-z0-9._-]+$".r

  // ---- 输出 ----

  final case class AgentLine(name: String, description: String) derives JsonEncoder
  final case class Group(group: Option[String], agents: List[AgentLine]) derives JsonEncoder

  final case class RoleLine(name: String, description: String, allow: List[String], deny: List[String]) derives JsonEncoder

  final case class AgentView(
      name: String,
      id: String,
      description: Option[String],
      group: Option[String],
      archived: Boolean,
      model: Option[String],
      roles: List[String],
      allow: List[String],
      deny: List[String],
      tools: List[String],
      assets: List[String],
      @jsonField("available_roles") availableRoles: List[RoleLine],
      @jsonField("all_tools") allTools: List[String],
      problems: List[String]
  ) derives JsonEncoder

  final case class Created(name: String, id: String, workspace: String, assets: String) derives JsonEncoder

  private def json[A: JsonEncoder](a: A): ToolOutcome[Nothing] = ToolOutcome.text(a.toJsonPretty)

  private def fail(e: AppError): ToolFailure = ToolFailure.fromAppError(e)

  val ListAgentsDef = ToolDef[ToolContext, NoArgs](
    "list_agents",
    "列出全部 agent 和各自管什么（按分组）。委派前用它找该交给谁。归档的不列。",
    Access.Read,
    display = _ => Display.JsonData
  )

  val GetAgentDef = ToolDef[ToolContext, AgentRef](
    "get_agent",
    "看一个 agent 的配置、最终能用的工具（tools）和资源（assets：`种类:名字`，密钥对 secret 后面括号里是算法和地址：以太坊地址或 ed25519 公钥的 base58，即 Solana 地址）、全部角色与全部内置工具。看自己的用自己的名字。",
    Access.Read,
    display = _ => Display.JsonData
  )

  val CreateAgentDef = ToolDef[ToolContext, CreateAgent](
    "create_agent",
    "新建一个长期存在的 agent（有自己的记忆、skill、工作目录），例如以后会反复委派的专人。一次性的活委派给自己（delegate_task / ask_agent 用自己的名字），不用新建。",
    Access.Admin,
    Scheduling.Ordered,
    _ => Display.JsonData
  )

  val DeleteAgentDef = ToolDef[ToolContext, AgentRef](
    "delete_agent",
    "删除另一个 agent：连同它的会话、记忆、私有资源（仍被别人用着的转给平台）、触发器和工作目录，不可撤销。它忙时拒绝。不能删自己。",
    Access.Admin,
    Scheduling.Ordered
  )

  val VaultSetDef = ToolDef[ToolContext, VaultSet](
    "vault_set",
    "把 secret 存进你的 `secrets/<KEY>.toml`：缺省加密，不保密的配置可在新建时选 `plain` 明文存（新 key 归你；改已有的要有改它的权限，保存方式沿用原来的），值不进会话记录。之后用 `run_shell(secrets=[KEY])` / `skill_run(secrets=[KEY])` 当环境变量用，或在 MCP 配置里写 `${vault:KEY}`。要用户给的密钥别让他贴进聊天（会留在会话记录里、发给模型），用 request_secret 请他在填写卡里填。",
    Access.Write,
    Scheduling.Ordered
  )

  val SshCertificateDef = ToolDef[ToolContext, SshCertificate](
    "ssh_certificate",
    "用 ed25519 密钥对类的 SSH CA 签一张短期证书来登录服务器：平台现生成一把临时钥匙；CA 是 passkey 加密的等用户在界面上用 passkey 批准（每张都要批，期间这个调用一直等着），服务端保管的直接签；返回钥匙路径；之后 `ssh -i <钥匙> -l <账户> <ssh 主机>`（账户要和证书里的一致，ssh 配置里那台的 User 不同时以 -l 为准；scp、rsync 同样带 -i），证书在钥匙旁的 `-cert.pub`，ssh 自动带上。「账户@主机」里的主机是服务器上认的名字，不一定是 ssh 别名。到期后重新申请。",
    Access.Write
  )

  /** 本领域工具的静态定义（进全部内置工具目录）。 */
  val specs: List[ToolSpec] = List(ListAgentsDef, GetAgentDef, CreateAgentDef, DeleteAgentDef, VaultSetDef, SshCertificateDef).map(_.spec) :+ SignTool.SignDef.spec

  def all(
      agents: Agents,
      resources: Resources,
      store: tree.AssetStore,
      vault: Vault,
      catalog: ToolCatalog,
      paths: ResourcePaths
  ): List[Tool[ToolContext, Nothing]] =

    val listAgents = ListAgentsDef { (_, _) =>
      (for
        as   <- agents.list.map(_.filter(_.state == AgentState.Active))
        snap <- store.snapshot
      yield
        val lines = as.map(a => (snap.profiles.get(a.name).flatMap(_.group), AgentLine(a.name.value, snap.profiles.get(a.name).fold("（agent.toml 没加载）")(_.description))))
        val groups = lines.groupMap(_._1)(_._2).toList.sortBy((g, _) => (g.isDefined, g.getOrElse("")))
        json(groups.map((g, ls) => Group(g, ls.sortBy(_.name))))
      ).mapError(fail)
    }

    // 密钥对 secret 附上公开身份（#1098），签名前不用先签一条去取地址
    def identityOf(snap: tree.Snapshot, g: AssetGrant): String = g.kind match
      case AssetKind.Secret =>
        snap.secret(g.name).map(_.content.body.content).collect { case SecretContent.KeyPair(i, _) => s"（${i.short}）" }.getOrElse("")
      case _ => ""

    def view(a: AgentRecord): IO[AppError, AgentView] =
      for
        eff    <- resources.effective(a.id)
        snap   <- store.snapshot
        access <- store.access
        grants  = access.config.grantsOf(a.id)
        prof    = snap.profiles.get(a.name)
        roles   = access.config.roleNames.map(n => access.config.role(n).map(r => RoleLine(n.value, r.description, r.allow.map(_.text), r.deny.map(_.text))))
      yield AgentView(
        name = a.name.value,
        id = a.id.value,
        description = prof.map(_.description),
        group = prof.flatMap(_.group),
        archived = a.state == AgentState.Archived,
        model = prof.map(_.model),
        roles = eff.permissions.roles.filterNot(_ == BuiltinRole.Base.roleName).map(_.value),
        allow = grants.allow.map(_.text),
        deny = grants.deny.map(_.text),
        tools = eff.tools.map(_.name).sorted,
        assets = eff.assets.map(g => s"${g.kind.label}:${g.name}${identityOf(snap, g)}") ++ List(s"${AssetKind.Memory.label}:${a.name.value}（私有）"),
        availableRoles = roles.flatten,
        allTools = catalog.tools.map(_.name).sorted,
        problems = snap.problems.filter(_.owner.contains(Owner.Agent(a.name))).map(p => s"${p.path}：${p.reason}")
      )

    val getAgent = GetAgentDef { (in, _) =>
      agents.resolve(in.agent).flatMap(view).map(json(_)).mapError(fail)
    }

    val createAgent = CreateAgentDef { (in, _) =>
      (for
        rec <- agents.create(NewAgent(in.name, in.description, in.model, in.group, in.roles, in.allow, in.deny))
      yield json(Created(rec.name.value, rec.id.value, paths.workspace(rec.id).toString, paths.assets.resolve(AssetPath.ownerDir(Owner.Agent(rec.name))).toString)))
        .mapError(fail)
    }

    val deleteAgent = DeleteAgentDef { (in, ctx) =>
      (for
        a <- agents.resolve(in.agent)
        _ <- ZIO.when(a.id == ctx.agent)(ZIO.fail(AppError.invalid("不能删除自己")))
        _ <- agents.delete(a.id)
      yield ToolOutcome.text(s"已删除 agent ${a.name.value}。")).mapError(fail)
    }

    val vaultSet = VaultSetDef { (in, ctx) =>
      vault
        .set(in.key, SecretInput.ByAgent(ctx.agent, in.value, in.usage, if in.plain then NewStorage.Plain else NewStorage.Encrypted), Some(in.description))
        .map(created =>
          ToolOutcome.text(
            if created then s"已新建 secret ${in.key}（${if in.plain then "明文" else "加密"}保存）。"
            else s"已更新 secret ${in.key}（保存方式沿用原来的）。"
          )
        )
        .mapError(fail)
    }

    val sshCertificate = SshCertificateDef { (in, ctx) =>
      (for
        _ <- ZIO.when(in.logins.isEmpty)(ZIO.fail(AppError.invalid("logins 至少写一个「账户@主机」")))
        _ <- ZIO.foreachDiscard(in.logins.filterNot(Login.matches))(l => ZIO.fail(AppError.invalid(s"$l 不是「账户@主机」的写法")))
        _ <- ZIO.when(in.minutes <= 0)(ZIO.fail(AppError.invalid("minutes 要大于 0")))
        me  <- agents.get(ctx.agent)
        key <- SshKeys.generate
        req  = muliao.contract.SshCertRequest(key.publicKey.line(""), in.logins.distinct, in.minutes, in.sourceAddress.map(_.trim).filter(_.nonEmpty), s"muliao:${me.name.value}:${ctx.session.value}")
        what = s"签 SSH 证书：可登 ${req.principals.mkString("、")}，${req.minutes} 分钟${req.sourceAddress.fold("")(a => s"，只限从 $a")}"
        cert <- vault.sign(ctx.agent, in.ca, muliao.contract.SignContent.SshCert(req), muliao.contract.AskPurpose(muliao.contract.AskOrigin.Call(ctx.session, ctx.call), what))
        path <- SshKeys.save(key, cert, req.keyId)
      yield ToolOutcome.text(
        s"证书已签好，可登 ${req.principals.mkString("、")}，批准后 ${req.minutes} 分钟内有效。\n钥匙：$path（证书 $path-cert.pub）\n用法：ssh -i $path -l <账户> <ssh 主机>"
      )).mapError(fail)
    }

    List(listAgents, getAgent, createAgent, deleteAgent, vaultSet, sshCertificate, SignTool.tool(vault))
