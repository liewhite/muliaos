package muliao.platform.http

import zio.*
import zio.http.{Method, Request, Response, Routes, Server, URL, handler}
import zio.test.*
import zio.test.TestAspect.*

object OutboundHttpSpec extends ZIOSpecDefault:

  /** 本地服务：首字节前沉默 `silence` 再回 200，返回端口。 */
  private def silentServer(silence: Duration): ZIO[Scope, Throwable, Int] =
    val routes = Routes(Method.GET / "slow" -> handler(ZIO.sleep(silence).as(Response.ok)))
    ((ZLayer.succeed(Server.Config.default.port(0)) ++ ZLayer.succeed(zio.http.netty.NettyConfig.defaultWithFastShutdown)) >>> Server.customized).build
      .flatMap(env => Server.install(routes).provideEnvironment(env))

  private def get(requestTimeoutSeconds: Int, silence: Duration) =
    ZIO.scoped {
      silentServer(silence).flatMap { port =>
        // 用 exchange：它没有 send 那层整体时限，只剩连接上的沉默时限
        ZIO.serviceWithZIO[OutboundHttp](_.exchange(Request.get(URL.decode(s"http://127.0.0.1:$port/slow").toOption.get))).map(_.status.code).either
      }
    }.provide(ZLayer.succeed(HttpSettings(requestTimeoutSeconds = requestTimeoutSeconds)) ++ SystemProxy.fixed(ProxySettings.direct) >>> OutboundHttp.layer)

  def spec = suite("OutboundHttp")(
    // zio-http 默认连接 50 秒没数据就关，模型首字前常超过 50 秒（#1685）：连接上沉默多久由配置定
    test("连接上的沉默时限取自 request_timeout_seconds") {
      for
        cut <- get(requestTimeoutSeconds = 1, silence = 2.seconds)
        ok  <- get(requestTimeoutSeconds = 5, silence = 2.seconds)
      yield assertTrue(cut.isLeft, ok == Right(200))
    }
  ) @@ withLiveClock @@ timeout(30.seconds)
