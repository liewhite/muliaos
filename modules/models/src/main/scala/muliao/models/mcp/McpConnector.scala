package muliao.models.mcp

import io.modelcontextprotocol.client.{McpClient, McpSyncClient}
import io.modelcontextprotocol.client.transport.HttpClientStreamableHttpTransport
import io.modelcontextprotocol.json.{McpJsonDefaults, McpJsonMapper}
import io.modelcontextprotocol.spec.{McpClientTransport, McpError, McpSchema}
import muliao.contract.AgentId
import muliao.exec.{CommandSpec, Exec, Masker, Program, Sandbox, SecretEnv}
import muliao.platform.AppError
import muliao.platform.http.{ProxySettings, SystemProxy}
import muliao.toolkit.*
import zio.*
import zio.json.*
import zio.json.ast.Json

import java.net.{InetSocketAddress, Proxy, ProxySelector, SocketAddress, URI}
import java.net.http.{HttpClient, HttpRequest}
import java.nio.file.Path
import java.util.Base64
import java.util.concurrent.TimeUnit
import scala.jdk.CollectionConverters.*

/** stdio server 以谁的身份跑：工作目录与写沙箱（由调用方按使用者的权限算好）。 */
final case class Launch(cwd: Path, sandbox: Sandbox)

/** 一次连接的结果：连上的 server 的全部工具，和没连上的 server 要告诉模型的话（已打码）。 */
final case class Connected(tools: Chunk[Tool[Any, Nothing]], problems: Chunk[String])

/** MCP 客户端：把 MCP server 连成给 agent 的工具。协议细节交给官方 MCP Java SDK。
  *
  *   - 连接按（使用者，server）复用（#2535）：配置没变就接着用，变了（连接方式、用到的 secret 的值、工作目录或写沙箱）重连；
  *     调用方的 scope 结束只是放手，没人用满 [[McpConnector.IdleTimeout]] 才断开；调用时连接出错就作废、取时 stdio 进程已退出就重连；
  *   - 一个 server 出问题只影响它自己：secret 取不到、连不上、列不出工具，这次就没有它的工具，原因进 [[Connected.problems]]；
  *   - 工具名是 `<server>_<工具名>`；
  *   - 连接、调用的错误与工具结果里出现代入的 secret 明文就打码成 `[secret:名字]`；
  *   - 断开时 stdio server 的整个进程组被结束；服务关闭时全部断开。
  */
trait McpConnector:
  /** 给 `owner` 拿到这些 server 的工具，用到调用方的 scope 结束。 */
  def connectAll(owner: AgentId, servers: Chunk[McpServerSpec], secrets: SecretLookup, launch: Launch): ZIO[Scope, Nothing, Connected]

  /** 试连一个 server，列出它的工具名（不带前缀）；单独连，用完即断，不进复用。连不上以领域错误交回（调用方改配置）。 */
  def probe(server: McpServerSpec, secrets: SecretLookup, launch: Launch): IO[AppError, Chunk[String]]

object McpConnector:
  /** 连上并列出工具最多等多久 */
  val ConnectTimeout: Duration = 30.seconds
  /** 一次工具调用最多等多久 */
  val CallTimeout: Duration = 10.minutes
  /** 连接没人用多久就断开（用户定，#2535） */
  val IdleTimeout: Duration = 30.minutes

  /** `connectTimeout`、`idleTimeout`：测试里用短的。 */
  def layer(connectTimeout: Duration = ConnectTimeout, idleTimeout: Duration = IdleTimeout): URLayer[SystemProxy, McpConnector] =
    ZLayer.scoped {
      for
        proxy <- ZIO.service[SystemProxy]
        pool  <- Ref.make(Map.empty[Key, Pooled])
        live   = Live(proxy, connectTimeout, idleTimeout, pool)
        _     <- live.sweep.repeat(Schedule.spaced(Duration.fromMillis(idleTimeout.toMillis / 10).min(1.minute))).forkScoped
        _     <- ZIO.addFinalizer(live.closeAll)
      yield live
    }

  private val mapper: McpJsonMapper = McpJsonDefaults.getMapper()

  /** 复用的单位：谁用哪个 server。 */
  private final case class Key(owner: AgentId, server: String)

  /** 一份连接按什么连的：连接方式（未代入）、用到的 secret 的版本、工作目录与写沙箱。不同就不能复用。 */
  private final case class Config(transport: McpTransport, revisions: Map[String, Option[Int]], launch: Launch)

  /** 一份连接现在的用法。 */
  private enum Use:
    /** 在池里可复用；`users` 为 0 时从 `idleSince` 起空闲。 */
    case Open(users: Int, idleSince: Long)
    /** 已移出池（配置变了、连接坏了）：还在用的人用完它，最后一个放手时断开。 */
    case Retiring(users: Int)
    case Closed

  /** 一份连接：断开就是关掉 `scope`（客户端、进程都在里面）。状态转换交回「要不要断开」，断开在转换之外做（优雅关闭最多等十几秒）。 */
  private final class Conn(val key: Key, val config: Config, scope: Scope.Closeable, use: Ref[Use]):
    private def close(now: Boolean): UIO[Unit] =
      (scope.close(Exit.unit) *> ZIO.logInfo(s"MCP server ${key.server}（${key.owner.value}）的连接已断开")).when(now).unit

    /** 接着用它；已作废的不能用。 */
    def acquire: UIO[Boolean] = use.modify {
      case Use.Open(u, t) => (true, Use.Open(u + 1, t))
      case other          => (false, other)
    }

    def release(now: Long): UIO[Unit] = use.modify {
      case Use.Open(u, _)  => (false, Use.Open(u - 1, now))
      case Use.Retiring(1) => (true, Use.Closed)
      case Use.Retiring(u) => (false, Use.Retiring(u - 1))
      case Use.Closed      => (false, Use.Closed)
    }.flatMap(close)

    /** 作废：没人用就当场断开，否则等最后一个放手。 */
    def retire: UIO[Unit] = use.modify {
      case Use.Open(0, _) => (true, Use.Closed)
      case Use.Open(u, _) => (false, Use.Retiring(u))
      case other          => (false, other)
    }.flatMap(close)

    /** 在 `cutoff` 之前就没人用了的断开；断开了交回 true。 */
    def expire(cutoff: Long): UIO[Boolean] = use.modify {
      case Use.Open(0, t) if t <= cutoff => (true, Use.Closed)
      case other                         => (false, other)
    }.tap(close)

    def forceClose: UIO[Unit] = use.getAndSet(Use.Closed).map(_ != Use.Closed).flatMap(close)

  /** 池里的一项：连接和连上的 server。 */
  private final case class Pooled(conn: Conn, link: Linked)

  /** 连上的 server：工具、server 还在不在（stdio 进程没退出；HTTP 总当在，坏了靠调用出错作废）。 */
  private final case class Linked(tools: Chunk[Tool[Any, Nothing]], alive: UIO[Boolean])

  private final case class Live(proxy: SystemProxy, connectTimeout: Duration, idleTimeout: Duration, pool: Ref[Map[Key, Pooled]]) extends McpConnector:

    def connectAll(owner: AgentId, servers: Chunk[McpServerSpec], secrets: SecretLookup, launch: Launch): ZIO[Scope, Nothing, Connected] =
      ZIO
        .foreachPar(servers)(s => lease(Key(owner, s.name), s, secrets, launch).either.map(s -> _))
        .map { results =>
          val connected = results.collect { case (_, Right(tools)) => tools }.flatten
          // 两个 server 的工具前缀后撞名：都不要，免得调错
          val dup   = connected.groupBy(_.spec.name).collect { case (n, ts) if ts.size > 1 => n }.toSet
          val tools = connected.filterNot(t => dup(t.spec.name))
          val problems = results.collect { case (s, Left(why)) => s"MCP server ${s.name} 这次不可用，它的工具没有加载：$why" } ++
            Chunk.fromIterable(dup.toList.sorted.map(n => s"MCP 工具名 $n 重名，都没有加载"))
          Connected(tools, problems)
        }
        .tap(c => ZIO.foreachDiscard(c.problems)(p => ZIO.logWarning(p)))

    /** 拿一个 server 的工具：池里有同配置、server 还在的就接着用，否则新连一份放进池（替下旧的）。调用方的 scope 结束时放手。 */
    private def lease(key: Key, server: McpServerSpec, secrets: SecretLookup, launch: Launch): ZIO[Scope, String, Chunk[Tool[Any, Nothing]]] =
      val config = Config(server.transport, server.transport.secretRefs.map(k => k -> secrets.revision(k)).toMap, launch)
      pool.get.map(_.get(key)).flatMap {
        case Some(p) if p.conn.config == config =>
          p.link.alive.flatMap {
            case true =>
              ZIO.uninterruptible(p.conn.acquire.tap(ok => ZIO.addFinalizer(release(p.conn)).when(ok))).flatMap { ok =>
                if ok then ZIO.succeed(p.link.tools) else fresh(key, server, config, secrets)
              }
            case false => retire(p.conn) *> fresh(key, server, config, secrets)
          }
        case other => ZIO.foreachDiscard(other)(p => retire(p.conn)) *> fresh(key, server, config, secrets)
      }

    /** 新连一份：连接活在自己的 scope 里（不随调用方结束），连上后放进池；连不上当场收掉已起的进程。 */
    private def fresh(key: Key, server: McpServerSpec, config: Config, secrets: SecretLookup): ZIO[Scope, String, Chunk[Tool[Any, Nothing]]] =
      ZIO.uninterruptibleMask { restore =>
        for
          scope <- Scope.make
          use   <- Ref.make[Use](Use.Open(1, 0L))
          conn   = Conn(key, config, scope, use)
          got   <- restore(scope.extend[Any](connect(server, secrets, config.launch, retire(conn)))).onError(c => scope.close(Exit.failCause(c)))
          _     <- ZIO.addFinalizer(release(conn))
          old   <- pool.modify(m => (m.get(key), m.updated(key, Pooled(conn, got))))
          _     <- ZIO.foreachDiscard(old)(_.conn.retire)
          _     <- ZIO.logInfo(s"MCP server ${key.server}（${key.owner.value}）已连上")
        yield got.tools
      }

    private def release(conn: Conn): UIO[Unit] = Clock.currentTime(TimeUnit.MILLISECONDS).flatMap(conn.release)

    /** 移出池（还是它的话）并作废。 */
    private def retire(conn: Conn): UIO[Unit] =
      pool.update(m => if m.get(conn.key).exists(_.conn eq conn) then m - conn.key else m) *> conn.retire

    /** 断开空闲满 [[idleTimeout]] 的。 */
    def sweep: UIO[Unit] =
      for
        now <- Clock.currentTime(TimeUnit.MILLISECONDS)
        ps  <- pool.get
        _ <- ZIO.foreachDiscard(ps.values) { p =>
               p.conn.expire(now - idleTimeout.toMillis).flatMap(closed =>
                 pool.update(m => if m.get(p.conn.key).exists(_.conn eq p.conn) then m - p.conn.key else m).when(closed)
               )
             }
      yield ()

    /** 服务关闭：全部断开。 */
    def closeAll: UIO[Unit] = pool.getAndSet(Map.empty).flatMap(ps => ZIO.foreachParDiscard(ps.values)(_.conn.forceClose))

    def probe(server: McpServerSpec, secrets: SecretLookup, launch: Launch): IO[AppError, Chunk[String]] =
      ZIO.scoped(connect(server, secrets, launch, ZIO.unit).map(_.tools.map(_.spec.name.stripPrefix(s"${server.name}_")))).mapError(AppError.invalid)

    /** 连一个 server；失败原因已打码。`broken`：调用时连接本身出错（不是 server 回了错误）时执行。 */
    private def connect(
        server: McpServerSpec,
        secrets: SecretLookup,
        launch: Launch,
        broken: UIO[Unit]
    ): ZIO[Scope, String, Linked] =
      VaultTemplate.fill(server.transport, secrets).mapError(_.message).flatMap { case Filled(transport, revealed) =>
        val masker = Masker(Chunk.fromIterable(revealed.values.map(SecretEnv(_, _))))
        val attempt =
          for
            opened <- open(server.name, transport, launch, masker)
            Opened(t, gone, alive, stderr) = opened
            client <- ZIO.acquireRelease(
                        ZIO.attemptBlocking(
                          McpClient
                            .sync(t)
                            .clientInfo(McpSchema.Implementation.builder("muliao", "1").build())
                            .requestTimeout(java.time.Duration.ofMillis(CallTimeout.toMillis))
                            .initializationTimeout(java.time.Duration.ofMillis(connectTimeout.toMillis))
                            .build()
                        )
                      )(c => ZIO.attemptBlocking(c.closeGracefully()).ignore)
            listed <- ZIO.attemptBlockingInterrupt { client.initialize(); listAll(client) }
                        .timeoutFail(new RuntimeException(s"${connectTimeout.toSeconds} 秒内没连上"))(connectTimeout)
                        .catchAll(e => ZIO.sleep(200.millis) *> stderr.flatMap(lines => ZIO.fail(withStderr(e, lines))))
          yield (listed.map(tool(server.name, client, masker, gone, broken)), alive)
        attempt.mapError(e => masker.mask(describe(e))).flatMap { case (tools, alive) =>
          ZIO.foreach(tools)(ZIO.fromEither(_)).map(Linked(_, alive))
        }
      }

    private def listAll(client: McpSyncClient): Chunk[McpSchema.Tool] =
      def loop(cursor: Option[String], acc: Chunk[McpSchema.Tool]): Chunk[McpSchema.Tool] =
        val page = cursor.fold(client.listTools())(client.listTools(_))
        val all  = acc ++ Chunk.fromIterable(page.tools.asScala)
        Option(page.nextCursor).filter(_.nonEmpty) match
          case Some(next) => loop(Some(next), all)
          case None       => all
      loop(None, Chunk.empty)

    private def withStderr(e: Throwable, lines: Chunk[String]): Throwable =
      if lines.isEmpty then e else RuntimeException(s"${describe(e)}（server 的标准错误：${lines.mkString(" / ")}）")

    /** 打开的连接：传输、「server 没了」的信号（stdio 进程退出时给出说明，调用中的请求据此尽早失败，不用等到超时）、
      * server 现在还在不在（不等）、最近的标准错误。
      */
    private final case class Opened(transport: McpClientTransport, gone: UIO[String], alive: UIO[Boolean], stderr: UIO[Chunk[String]])

    private def open(
        name: String,
        transport: McpTransport,
        launch: Launch,
        masker: Masker
    ): ZIO[Scope, Throwable, Opened] =
      transport match
        case McpTransport.Stdio(cmd, args, env) =>
          for
            command <- Exec.attach(CommandSpec(Program.Argv(cmd, args), launch.cwd, launch.sandbox, env))
            runtime <- ZIO.runtime[Any]
          yield
            val t = ExecStdioTransport(command, mapper, runtime, name, masker)
            Opened(t, command.exitCode.map(c => s"server 进程已退出（退出码 $c）"), command.exited.map(!_), t.recentErrors)
        case McpTransport.Http(url, headers) =>
          for
            uri      <- ZIO.attempt(URI(url))
            settings <- proxy.current
          yield
            val base     = s"${uri.getScheme}://${uri.getRawAuthority}"
            val endpoint = Option(uri.getRawPath).filter(_.nonEmpty).getOrElse("/") + Option(uri.getRawQuery).fold("")("?" + _)
            val request  = headers.foldLeft(HttpRequest.newBuilder())((b, h) => b.header(h._1, h._2))
            val t = HttpClientStreamableHttpTransport
              .builder(base)
              .endpoint(endpoint)
              .clientBuilder(HttpClient.newBuilder().proxy(selector(settings)).connectTimeout(java.time.Duration.ofSeconds(15)))
              .requestBuilder(request)
              .jsonMapper(mapper)
              .build()
            Opened(t, ZIO.never, ZIO.succeed(true), ZIO.succeed(Chunk.empty))

    private def describe(e: Throwable): String =
      val msgs = Iterator.iterate(e)(_.getCause).takeWhile(_ != null).take(4).map(t => Option(t.getMessage).getOrElse(t.getClass.getSimpleName))
      msgs.toList.distinct.mkString("：")

    /** 一个 MCP 工具 → 给 agent 的工具。名字不合规的（太长、有怪字符）不加载。 */
    private def tool(server: String, client: McpSyncClient, masker: Masker, gone: UIO[String], broken: UIO[Unit])(
        t: McpSchema.Tool
    ): Either[String, Tool[Any, Nothing]] =
      val name = s"${server}_${t.name}"
      Either.cond(ToolSpec.validName(name), (), s"工具名 $name 不合规（只能用字母、数字、_、-，最长 64 个字符）").map { _ =>
        val schema = mapper.writeValueAsString(Option(t.inputSchema).getOrElse(java.util.Map.of("type", "object"))).fromJson[Json].getOrElse(Json.Obj())
        val s      = ToolSpec(name, Option(t.description).getOrElse(""), schema, Access.Write, Scheduling.Concurrent, _ => Display.Plain, Set.empty)
        new Tool[Any, Nothing]:
          val spec = s
          def invoke(args: Json, ctx: Any): IO[ToolFailure, ToolOutcome[Nothing]] =
            args match
              case o: Json.Obj =>
                ZIO
                  .attemptBlockingInterrupt {
                    val map = mapper.readValue(o.toJson, classOf[java.util.Map[String, Object]])
                    client.callTool(McpSchema.CallToolRequest.builder(t.name).arguments(map).build())
                  }
                  // server 回了 JSON-RPC 错误（McpError）说明连接还好；别的（超时、传输出错、会话失效）作废连接，下次用时重连
                  .tapError(e => broken.unless(Iterator.iterate(e)(_.getCause).takeWhile(_ != null).exists(_.isInstanceOf[McpError])))
                  .mapError(e => ToolFailure.Rejected(masker.mask(s"调用 MCP 工具 $name 失败：${describe(e)}")))
                  .raceFirst(gone.flatMap(why => ZIO.fail(ToolFailure.Rejected(s"调用 MCP 工具 $name 失败：$why"))))
                  .flatMap(result(_, masker))
              case _ => ZIO.fail(ToolFailure.Rejected("参数整体：应是一个 JSON 对象。请对照参数说明改了再调用。"))
      }

    private def result(r: McpSchema.CallToolResult, masker: Masker): IO[ToolFailure, ToolOutcome[Nothing]] =
      val blocks: Chunk[ToolContent] = Chunk.fromIterable(Option(r.content).map(_.asScala).getOrElse(Nil)).map {
        case c: McpSchema.TextContent  => ToolContent.Text(masker.mask(c.text))
        case c: McpSchema.ImageContent => ToolContent.Image(Option(c.mimeType).getOrElse("image/png"), Chunk.fromArray(Base64.getDecoder.decode(c.data)))
        case c: McpSchema.AudioContent => ToolContent.Text(s"[音频内容（${c.mimeType}），无法展示]")
        case c: McpSchema.EmbeddedResource =>
          c.resource match
            case t: McpSchema.TextResourceContents => ToolContent.Text(masker.mask(t.text))
            case b                                => ToolContent.Text(s"[二进制资源 ${b.uri}（${Option(b.mimeType).getOrElse("未知类型")}）]")
        case c: McpSchema.ResourceLink => ToolContent.Text(s"[资源链接 ${c.name}：${c.uri}]")
        case other                     => ToolContent.Text(s"[不认识的内容类型 ${other.getClass.getSimpleName}]")
      }
      // 只有结构化结果、没有内容块时，把结构化结果作为 JSON 文本
      val content =
        if blocks.nonEmpty then blocks
        else Chunk.fromIterable(Option(r.structuredContent).map(sc => ToolContent.Text(masker.mask(mapper.writeValueAsString(sc)))))
      if Option(r.isError).exists(_.booleanValue) then
        ZIO.fail(ToolFailure.Rejected(content.collect { case ToolContent.Text(t) => t }.mkString("\n")))
      else ZIO.succeed(ToolOutcome.Completed(content))

  /** 按系统代理设置选代理（JDK HttpClient 用）。 */
  private def selector(s: ProxySettings): ProxySelector = new ProxySelector:
    def select(uri: URI): java.util.List[Proxy] =
      s.forUrl(uri.getScheme, uri.getHost) match
        case Some(p) => java.util.List.of(Proxy(Proxy.Type.HTTP, InetSocketAddress.createUnresolved(p.host, p.port)))
        case None    => java.util.List.of(Proxy.NO_PROXY)
    def connectFailed(uri: URI, sa: SocketAddress, ioe: java.io.IOException): Unit = ()
