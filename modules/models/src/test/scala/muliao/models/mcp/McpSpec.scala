package muliao.models.mcp

import muliao.contract.AgentId
import muliao.exec.{RealPath, Sandbox}
import muliao.platform.AppError
import muliao.platform.http.{ProxySettings, SystemProxy}
import muliao.toolkit.*
import zio.*
import zio.http.{Body, Header, Method, Request, Response, Routes, Server, Status, handler}
import zio.json.*
import zio.json.ast.Json
import zio.test.*
import zio.test.TestAspect.*

import java.nio.file.{Files, Path, Paths}

object McpSpec extends ZIOSpecDefault:

  val script: String = Paths.get(getClass.getResource("/mcp/demo_server.py").toURI).toString

  /** `rev`：TOKEN 存的值的版本（测改了 secret 就重连）。 */
  def secretsAt(rev: Int): SecretLookup = new SecretLookup:
    def reveal(key: String): IO[AppError, String] = key match
      case "TOKEN" => ZIO.succeed("tok-12345-secret")
      case other   => ZIO.fail(AppError.notFound(s"没有 secret $other"))
    def revision(key: String): Option[Int] = Option.when(key == "TOKEN")(rev)

  val secrets: SecretLookup = secretsAt(1)

  /** 每次一个新的使用者：并行的用例不共用连接（同一使用者同名 server 换了工作目录会替掉对方的连接）。 */
  def owner: AgentId = AgentId.wrap(java.util.UUID.randomUUID.toString)

  def pidIn(dir: Path): UIO[Long] = ZIO.succeed(Files.readString(dir.resolve("server.pid")).trim.toLong)

  def stdio(name: String, env: Map[String, String] = Map("TOKEN" -> "${vault:TOKEN}")) =
    McpServerSpec(name, McpTransport.Stdio("/usr/bin/python3", Chunk(script), env))

  def tempDir: UIO[Path] = ZIO.succeed(Files.createTempDirectory("muliao-mcp"))

  def call(tools: Chunk[Tool[Any, Nothing]], name: String, args: String = "{}"): IO[ToolFailure, ToolOutcome[Nothing]] =
    tools.find(_.spec.name == name).get.invoke(args.fromJson[Json].toOption.get, ())

  def text(o: ToolOutcome[Nothing]): String = o match
    case ToolOutcome.Completed(cs) => cs.collect { case ToolContent.Text(t) => t }.mkString

  def alive(pid: Long): UIO[Boolean] =
    ZIO.attemptBlocking(ProcessBuilder("/bin/kill", "-0", pid.toString).start().waitFor() == 0).orElseSucceed(false)

  /** 空闲 2 秒就断开（测复用与空闲断开，不真等 30 分钟）。共享的 layer 在测试切面之外建：在里面换成真时钟，清理空闲连接的 fiber 才按真时间跑。 */
  val connector = SystemProxy.fixed(ProxySettings.direct) >>> ZLayer.scoped(
    ZIO.withClockScoped(Clock.ClockLive) *> McpConnector.layer(idleTimeout = 2.seconds).build.map(_.get[McpConnector])
  )

  /** 只给「连不上」的用例用：连接等待 2 秒。连得上的用例仍用线上的等待时间，免得机器忙时起 server 慢而偶发失败。 */
  val quickConnector = SystemProxy.fixed(ProxySettings.direct) >>> McpConnector.layer(2.seconds)

  /** 最小的 Streamable HTTP MCP server：只认带对 Authorization 的请求，JSON 直接回应，`inits` 数收到几次 initialize（新连了几次）。工具 hello；
    * rpcerr 回 JSON-RPC 错误（server 还好），down 回 HTTP 500（连接出错）。
    */
  def httpRoutes(inits: java.util.concurrent.atomic.AtomicInteger) = Routes(
    Method.POST / "mcp" -> handler { (req: Request) =>
      if !req.rawHeader("authorization").contains("Bearer tok-12345-secret") then ZIO.succeed(Response.status(Status.Unauthorized))
      else
        req.body.asString.orDie.map { body =>
          val msg = body.fromJson[Json].toOption.get
          def field(j: Json, k: String) = j match
            case Json.Obj(fs) => fs.collectFirst { case (`k`, v) => v }
            case _            => None
          field(msg, "id") match
            case None => Response.status(Status.Accepted)
            case Some(id) =>
              val method = field(msg, "method").collect { case Json.Str(s) => s }.getOrElse("")
              val params = field(msg, "params").getOrElse(Json.Obj())
              val tool   = field(params, "name").collect { case Json.Str(s) => s }.getOrElse("")
              val result = method match
                case "initialize" =>
                  val _ = inits.incrementAndGet()
                  s"""{"protocolVersion":${field(params, "protocolVersion").map(_.toJson).getOrElse("null")},"capabilities":{"tools":{}},"serverInfo":{"name":"h","version":"1"}}"""
                case "tools/list" =>
                  """{"tools":[""" + List("hello", "rpcerr", "down").map(n => s"""{"name":"$n","description":"Hi.","inputSchema":{"type":"object"}}""").mkString(",") + "]}"
                case "tools/call" => """{"content":[{"type":"text","text":"hello from http"}]}"""
                case _            => "{}"
              val reply =
                if method == "tools/call" && tool == "rpcerr" then s"""{"jsonrpc":"2.0","id":${id.toJson},"error":{"code":-32602,"message":"bad args"}}"""
                else s"""{"jsonrpc":"2.0","id":${id.toJson},"result":$result}"""
              if method == "tools/call" && tool == "down" then Response.status(Status.InternalServerError)
              else Response(body = Body.fromString(reply)).addHeader(Header.ContentType(zio.http.MediaType.application.json))
        }
    },
    Method.GET / "mcp"    -> handler(Response.status(Status.MethodNotAllowed)),
    Method.DELETE / "mcp" -> handler(Response.ok)
  )

  def spec = suite("MCP 客户端")(
    test("stdio：工具带前缀、调用、出错交还模型、secret 打码、图片；放手后连接留着，空闲满时限整组结束") {
      for
        dir <- tempDir
        out <- ZIO.scoped {
                 for
                   c      <- ZIO.serviceWithZIO[McpConnector](_.connectAll(owner, Chunk(stdio("demo")), secrets, Launch(dir, Sandbox.Unrestricted)))
                   echo   <- call(c.tools, "demo_echo", """{"text":"你好"}""")
                   leak   <- call(c.tools, "demo_secret")
                   boom   <- call(c.tools, "demo_boom").flip
                   image  <- call(c.tools, "demo_image")
                   badArg <- call(c.tools, "demo_echo", "[1]").flip
                   pid    <- ZIO.succeed(Files.readString(dir.resolve("server.pid")).trim.toLong)
                   live   <- alive(pid)
                 yield (c, echo, leak, boom, image, badArg, pid, live)
               }
        (c, echo, leak, boom, image, badArg, pid, liveDuring) = out
        _         <- ZIO.sleep(200.millis)
        released  <- alive(pid)
        _         <- ZIO.sleep(3.seconds)
        liveAfter <- alive(pid)
      yield assertTrue(
        released,
        c.problems.isEmpty,
        c.tools.map(_.spec.name).toSet == Set("demo_echo", "demo_boom", "demo_secret", "demo_crash", "demo_image", "demo_touch"),
        c.tools.head.spec.inputSchema.toJson.contains("object"),
        text(echo) == "你好",
        text(leak) == "token=[secret:TOKEN]",
        boom == ToolFailure.Rejected("it broke"),
        image match
          case ToolOutcome.Completed(Chunk(ToolContent.Image("image/png", data))) => data.nonEmpty
          case _                                                                  => false,
        badArg.isInstanceOf[ToolFailure.Rejected],
        liveDuring,
        !liveAfter
      )
    },
    test("server 进程退出：调用尽快失败，不等到超时") {
      for
        dir <- tempDir
        r <- ZIO.scoped {
               for
                 c <- ZIO.serviceWithZIO[McpConnector](_.connectAll(owner, Chunk(stdio("demo")), secrets, Launch(dir, Sandbox.Unrestricted)))
                 e <- call(c.tools, "demo_crash").flip.timed
               yield e
             }
        (took, e) = r
      yield assertTrue(took < 10.seconds, e match
        case ToolFailure.Rejected(m) => m.contains("退出")
        case _                       => false)
    },
    test("复用：同一使用者同配置接着用同一个进程；换使用者、改连接方式、改 secret 的值各自新连，替下的没人用就断开") {
      val a = AgentId.wrap("reuse-a")
      val b = AgentId.wrap("reuse-b")
      for
        dir <- tempDir
        // 拿一次工具、调一次 echo，放手；交回这时的进程号（新连的 server 启动时覆写 server.pid）
        lease = (o: AgentId, s: McpServerSpec, l: SecretLookup) =>
                  ZIO.scoped(
                    ZIO.serviceWithZIO[McpConnector](_.connectAll(o, Chunk(s), l, Launch(dir, Sandbox.Unrestricted)))
                      .flatMap(c => call(c.tools, "demo_echo", """{"text":"hi"}""")) *> pidIn(dir)
                  )
        p1 <- lease(a, stdio("demo"), secrets)
        p2 <- lease(a, stdio("demo"), secrets)
        p3 <- lease(b, stdio("demo"), secrets)
        l1 <- alive(p1)
        p4 <- lease(a, stdio("demo", Map("TOKEN" -> "${vault:TOKEN}", "X" -> "1")), secrets)
        p5 <- lease(a, stdio("demo", Map("TOKEN" -> "${vault:TOKEN}", "X" -> "1")), secretsAt(2))
        _  <- ZIO.sleep(300.millis)
        d1 <- alive(p1)
        d4 <- alive(p4)
        l5 <- alive(p5)
      yield assertTrue(p2 == p1, p3 != p1, l1, p4 != p1, p5 != p4, !d1, !d4, l5)
    },
    test("被替下时还有人在用：等最后一个放手才断开") {
      val a = AgentId.wrap("retire-a")
      for
        dir   <- tempDir
        get    = (s: McpServerSpec) => ZIO.serviceWithZIO[McpConnector](_.connectAll(a, Chunk(s), secrets, Launch(dir, Sandbox.Unrestricted)))
        r     <- ZIO.scoped {
                   for
                     c1   <- get(stdio("demo"))
                     p1   <- pidIn(dir)
                     _    <- ZIO.scoped(get(stdio("demo", Map("TOKEN" -> "${vault:TOKEN}", "X" -> "2"))))
                     _    <- ZIO.sleep(300.millis)
                     held <- alive(p1)
                     echo <- call(c1.tools, "demo_echo", """{"text":"still"}""")
                   yield (p1, held, echo)
                 }
        (p1, held, echo) = r
        _     <- ZIO.sleep(300.millis)
        after <- alive(p1)
      yield assertTrue(held, text(echo) == "still", !after)
    },
    test("服务关闭时全部断开") {
      for
        dir <- tempDir
        pid <- ZIO.scoped {
                 for
                   env <- (SystemProxy.fixed(ProxySettings.direct) >>> McpConnector.layer()).build
                   _   <- ZIO.scoped(env.get[McpConnector].connectAll(owner, Chunk(stdio("demo")), secrets, Launch(dir, Sandbox.Unrestricted)))
                   p   <- pidIn(dir)
                   up  <- alive(p)
                 yield (p, up)
               }
        _    <- ZIO.sleep(300.millis)
        down <- alive(pid._1)
      yield assertTrue(pid._2, !down)
    },
    test("server 进程退出后作废，下次用时重连") {
      val a = AgentId.wrap("crash-a")
      for
        dir <- tempDir
        get  = ZIO.serviceWithZIO[McpConnector](_.connectAll(a, Chunk(stdio("demo")), secrets, Launch(dir, Sandbox.Unrestricted)))
        p1  <- ZIO.scoped(get.flatMap(c => call(c.tools, "demo_crash").flip) *> pidIn(dir))
        _   <- ZIO.sleep(300.millis)
        r   <- ZIO.scoped(get.flatMap(c => call(c.tools, "demo_echo", """{"text":"again"}""")).zip(pidIn(dir)))
      yield assertTrue(text(r._1) == "again", r._2 != p1)
    },
    test("HTTP：server 回 JSON-RPC 错误接着复用，调用时连接出错就作废、下次重连") {
      val a     = AgentId.wrap("http-a")
      val inits = java.util.concurrent.atomic.AtomicInteger(0)
      ZIO.scoped {
        for
          env  <- ((ZLayer.succeed(Server.Config.default.port(0)) ++ ZLayer.succeed(zio.http.netty.NettyConfig.defaultWithFastShutdown)) >>> Server.customized).build
          port <- Server.install(httpRoutes(inits)).provideEnvironment(env)
          dir  <- tempDir
          spec  = McpServerSpec("web", McpTransport.Http(s"http://127.0.0.1:$port/mcp", Map("Authorization" -> "Bearer ${vault:TOKEN}")))
          use   = (tool: String) =>
                    ZIO.scoped(ZIO.serviceWithZIO[McpConnector](_.connectAll(a, Chunk(spec), secrets, Launch(dir, Sandbox.Unrestricted))).flatMap(c => call(c.tools, tool).either))
          e1   <- use("web_rpcerr")
          n1    = inits.get
          _    <- use("web_down")
          n2    = inits.get
          h    <- use("web_hello")
          n3    = inits.get
        yield assertTrue(e1.isLeft, n1 == 1, n2 == 1, n3 == 2, h.exists(text(_) == "hello from http"))
      }
    },
    test("一个 server 出问题只影响它自己：取不到 secret、命令起不来的跳过并说明原因") {
      for
        dir <- tempDir
        c <- ZIO.scoped(
               ZIO.serviceWithZIO[McpConnector](
                 _.connectAll(owner,
                   Chunk(stdio("good"), stdio("nokey", Map("X" -> "${vault:MISSING}")), McpServerSpec("nocmd", McpTransport.Stdio("/no/such/cmd", Chunk.empty, Map.empty))),
                   secrets,
                   Launch(dir, Sandbox.Unrestricted)
                 )
               )
             )
      yield assertTrue(
        c.tools.forall(_.spec.name.startsWith("good_")),
        c.tools.nonEmpty,
        c.problems.size == 2,
        c.problems.exists(p => p.contains("nokey") && p.contains("MISSING")),
        c.problems.exists(p => p.contains("nocmd") && p.contains("/no/such/cmd"))
      )
    },
    test("连不上的 server 当场收掉已起的进程，不等这次连接的 scope 结束") {
      for
        dir <- tempDir
        // 起得来但关掉标准输出、不说协议：初始化等到超时失败（本用例把连接等待换成 2 秒，不真等线上的 30 秒）
        r <- ZIO.scoped {
               for
                 c    <- ZIO.serviceWithZIO[McpConnector](_.connectAll(owner,
                           Chunk(McpServerSpec("mute", McpTransport.Stdio("/bin/bash", Chunk("-c", "echo $$ > mute.pid; exec 1>&-; sleep 30"), Map.empty))),
                           secrets,
                           Launch(dir, Sandbox.Unrestricted)
                         )).provideSomeLayer[Scope](quickConnector).timeout(15.seconds)
                 pid  <- ZIO.succeed(Files.readString(dir.resolve("mute.pid")).trim.toLong)
                 _    <- ZIO.sleep(500.millis)
                 live <- alive(pid)
               yield (c, live)
             }
      yield assertTrue(r._1.exists(_.problems.size == 1), !r._2)
    },
    test("stdio server 关在写沙箱里：只能写给定目录") {
      for
        dir     <- tempDir
        outside <- tempDir
        real    <- RealPath.resolve(dir)
        r <- ZIO.scoped {
               for
                 c   <- ZIO.serviceWithZIO[McpConnector](_.connectAll(owner, Chunk(stdio("demo")), secrets, Launch(dir, Sandbox.Confined(Chunk(real)))))
                 in  <- call(c.tools, "demo_touch", s"""{"path":"${dir.resolve("a")}"}""")
                 out <- call(c.tools, "demo_touch", s"""{"path":"${outside.resolve("b")}"}""").flip
               yield (in, out)
             }
      yield assertTrue(text(r._1) == "ok", r._2 match
        case ToolFailure.Rejected(m) => m.contains("denied")
        case _                       => false, !Files.exists(outside.resolve("b")))
    },
    test("HTTP：请求头代入 secret；试连列出不带前缀的工具名；连不上的试连是领域错误") {
      ZIO.scoped {
        for
          env  <- ((ZLayer.succeed(Server.Config.default.port(0)) ++ ZLayer.succeed(zio.http.netty.NettyConfig.defaultWithFastShutdown)) >>> Server.customized).build // 快速关闭，不等 2 秒安静期
          port <- Server.install(httpRoutes(java.util.concurrent.atomic.AtomicInteger(0))).provideEnvironment(env)
          dir  <- tempDir
          spec  = McpServerSpec("web", McpTransport.Http(s"http://127.0.0.1:$port/mcp", Map("Authorization" -> "Bearer ${vault:TOKEN}")))
          names <- ZIO.serviceWithZIO[McpConnector](_.probe(spec, secrets, Launch(dir, Sandbox.Unrestricted)))
          c     <- ZIO.serviceWithZIO[McpConnector](_.connectAll(owner, Chunk(spec), secrets, Launch(dir, Sandbox.Unrestricted)))
          hello <- call(c.tools, "web_hello")
          wrong  = McpServerSpec("web", McpTransport.Http(s"http://127.0.0.1:$port/mcp", Map("Authorization" -> "Bearer nope")))
          bad   <- ZIO.serviceWithZIO[McpConnector](_.probe(wrong, secrets, Launch(dir, Sandbox.Unrestricted))).flip
        yield assertTrue(names == Chunk("hello", "rpcerr", "down"), text(hello) == "hello from http", bad match
          case AppError.Domain(_, _) => true
          case _                     => false)
      }
    },
    test("模板：代入并交回用到的明文；不在 toString 里") {
      for Filled(s, r) <- VaultTemplate.fill("a ${vault:TOKEN} b ${vault:TOKEN}", secrets)
      yield assertTrue(s == "a tok-12345-secret b tok-12345-secret", r.values == Map("TOKEN" -> "tok-12345-secret"), !r.toString.contains("tok-"))
    }
  ).provideLayerShared(connector) @@ withLiveClock @@ timeout(120.seconds)
