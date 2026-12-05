package muliao.platform.http

import zio.*
import zio.http.{Request, URL}
import zio.test.*
import zio.test.TestAspect.*

object OutboundHttpSpec extends ZIOSpecDefault:

  /** 本地服务：首字节前沉默 `silenceMillis` 再回 200。 */
  private def silentServer(silenceMillis: Long): ZIO[Scope, Throwable, Int] =
    ZIO.acquireRelease(ZIO.attempt {
      val srv = com.sun.net.httpserver.HttpServer.create(java.net.InetSocketAddress("127.0.0.1", 0), 0)
      srv.createContext(
        "/",
        ex =>
          Thread.sleep(silenceMillis)
          val b = "ok".getBytes
          ex.sendResponseHeaders(200, b.length.toLong)
          ex.getResponseBody.write(b)
          ex.close()
      )
      srv.setExecutor(java.util.concurrent.Executors.newCachedThreadPool())
      srv.start()
      srv
    })(srv => ZIO.succeed(srv.stop(0))).map(_.getAddress.getPort)

  private def get(requestTimeoutSeconds: Int, silenceMillis: Long) =
    ZIO.scoped {
      silentServer(silenceMillis).flatMap { port =>
        // 用 exchange：它没有 send 那层整体时限，只剩连接上的沉默时限
        ZIO.serviceWithZIO[OutboundHttp](_.exchange(Request.get(URL.decode(s"http://127.0.0.1:$port/").toOption.get))).map(_.status.code).either
      }
    }.provide(ZLayer.succeed(HttpSettings(requestTimeoutSeconds = requestTimeoutSeconds)) ++ SystemProxy.fixed(ProxySettings.direct) >>> OutboundHttp.layer)

  def spec = suite("OutboundHttp")(
    // zio-http 默认连接 50 秒没数据就关，模型首字前常超过 50 秒（#1685）：连接上沉默多久由配置定
    test("连接上的沉默时限取自 request_timeout_seconds") {
      for
        cut <- get(requestTimeoutSeconds = 1, silenceMillis = 2000)
        ok  <- get(requestTimeoutSeconds = 5, silenceMillis = 2000)
      yield assertTrue(cut.isLeft, ok == Right(200))
    }
  ) @@ withLiveClock @@ timeout(30.seconds)
