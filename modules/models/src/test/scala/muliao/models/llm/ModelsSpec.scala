package muliao.models.llm

import muliao.models.llm.JsonPath.*
import muliao.platform.AppError
import muliao.platform.http.OutboundHttp
import muliao.toolkit.ToolContent
import zio.*
import zio.http.{Body, Request, Response}
import zio.json.*
import zio.json.ast.Json
import zio.stream.*
import zio.test.*

import java.awt.image.BufferedImage
import java.io.ByteArrayOutputStream
import javax.imageio.ImageIO

/** 协议客户端：用真实服务商录下的响应（`resources/fixtures/` 下的 `.sse`，录法见 docs/stack.md「模型接入」）测读流，用构造的请求测请求体。 */
object ModelsSpec extends ZIOSpecDefault:

  def fixture(name: String): Chunk[Byte] =
    Chunk.fromArray(getClass.getResourceAsStream(s"/fixtures/$name").readAllBytes())

  def decode(wire: Wire, bytes: Chunk[Byte]): IO[AppError, Chunk[ReplyEvent]] =
    Models.decode(wire, ZStream.fromChunk(bytes).rechunk(97), 1.minute, "test").runCollect

  def finished(events: Chunk[ReplyEvent]): Reply = events.last match
    case ReplyEvent.Finished(r) => r
    case other                  => throw RuntimeException(s"最后一个事件不是 Finished：$other")

  def folded(events: Chunk[ReplyEvent]): Chunk[ReplyPart] =
    events.init.foldLeft(ReplyBuilder.empty)((b, e) => b(e).fold(m => throw RuntimeException(m), identity)).parts

  def sse(events: String*): Chunk[Byte] =
    Chunk.fromArray(events.map(e => s"data: $e\n\n").mkString.getBytes("UTF-8"))

  def png(w: Int, h: Int): Chunk[Byte] =
    val img = BufferedImage(w, h, BufferedImage.TYPE_INT_RGB)
    for x <- 0 until w by 7; y <- 0 until h by 5 do img.setRGB(x, y, (x * 31 + y * 17) & 0xffffff)
    val out = ByteArrayOutputStream()
    ImageIO.write(img, "png", out)
    Chunk.fromArray(out.toByteArray)

  val tool = ToolDef("get_weather", "Get the weather.", obj("type" -> s("object")))

  def spec = suite("模型接入")(
    suite("读流（录下的真实响应）")(
      test("Anthropic：工具调用、用量含缓存写") {
        for events <- decode(AnthropicWire, fixture("anthropic-tool-call.sse"))
        yield
          val r = finished(events)
          assertTrue(
            r.parts == Chunk(ReplyPart.ToolCall("toolu_01NeqNScbKM9mDkSksu59Bdq", "get_weather", """{"city": "Paris"}""")),
            r.usage == Usage(input = 122 + 808, output = 50, cacheRead = 0, cacheWrite = 808),
            r.stopReason.contains("tool_use"),
            r.model == "claude-sonnet-5-5",
            folded(events) == r.shown
          )
      },
      test("OpenAI Responses：工具调用带输出项编号") {
        for events <- decode(OpenAiResponsesWire, fixture("openai-tool-call.sse"))
        yield
          val r    = finished(events)
          val call = r.toolCalls.head
          assertTrue(
            r.toolCalls.size == 1,
            call.name == "get_weather",
            call.args.fromJson[Json].toOption.flatMap(_.at("city").str).contains("Paris"),
            call.seal.flatMap(_.data.at("id").str).exists(_.startsWith("fc_")),
            r.usage.input > 0,
            folded(events) == r.shown
          )
      },
      test("OpenAI Responses：推理项不报告，整项（含加密内容）留在正文前面") {
        for events <- decode(OpenAiResponsesWire, fixture("openai-reasoning.sse"))
        yield
          val r = finished(events)
          assertTrue(
            r.parts.head match
              case ReplyPart.Reasoning(Seal(Protocol.OpenAiResponses, item)) => item.at("encrypted_content").str.exists(_.nonEmpty)
              case _                                                         => false
            ,
            r.shown.size == 1,
            r.shown.collectFirst { case t: ReplyPart.Text => t }.exists(_.seal.flatMap(_.data.at("id").str).exists(_.nonEmpty)),
            folded(events) == r.shown
          )
      },
      test("Anthropic：思考块不报告，整块（文字与签名接全）留在正文前面") {
        for events <- decode(AnthropicWire, fixture("anthropic-thinking.sse"))
        yield
          val r = finished(events)
          assertTrue(
            r.parts.head match
              case ReplyPart.Reasoning(Seal(Protocol.Anthropic, b)) =>
                b.at("type").str.contains("thinking") && b.at("thinking").str.exists(_.nonEmpty) && b.at("signature").str.exists(_.nonEmpty)
              case _ => false
            ,
            r.shown.nonEmpty,
            r.shown.forall(_.isInstanceOf[ReplyPart.Text]),
            folded(events) == r.shown
          )
      },
      test("思考块按协议里的先后插回报告过的段之间") {
        val (a, b) = (ReplyPart.Text("a"), ReplyPart.Text("b")): (ShownPart, ShownPart)
        val (x, y) = (obj("n" -> s("x")), obj("n" -> s("y")))
        val slots  = Map(3L -> Slot.Shown(1), 0L -> Slot.Held(0, x), 1L -> Slot.Shown(0), 2L -> Slot.Held(1, y))
        val r      = (j: Json) => ReplyPart.Reasoning(Seal(Protocol.Anthropic, j))
        assertTrue(Slot.interleave(Chunk(a, b), slots, Protocol.Anthropic) == Chunk(r(x), a, r(y), b))
      },
      test("流没收完就断了：暂时性失败") {
        val whole = String(fixture("anthropic-tool-call.sse").toArray, "UTF-8")
        val cut   = Chunk.fromArray(whole.take(whole.indexOf("event: message_stop")).getBytes("UTF-8"))
        for e <- decode(AnthropicWire, cut).flip
        yield assertTrue(e.isTransient)
      },
      test("流内错误：过载是暂时性的，请求错误不是") {
        val start = """{"type":"message_start","message":{"model":"m","id":"x","usage":{}}}"""
        for
          a <- decode(AnthropicWire, sse(start, """{"type":"error","error":{"type":"overloaded_error","message":"busy"}}""")).flip
          b <- decode(AnthropicWire, sse(start, """{"type":"error","error":{"type":"invalid_request_error","message":"bad"}}""")).flip
          c <- decode(OpenAiResponsesWire, sse("""{"type":"response.failed","response":{"error":{"code":"rate_limit_exceeded","message":"slow"}}}""")).flip
        yield assertTrue(a.isTransient, !b.isTransient, c.isTransient)
      },
      test("安全分类器拒答（stop_reason=refusal）：永久失败、带上类别与说明，不当一条空回复") {
        val start = """{"type":"message_start","message":{"model":"m","id":"x","usage":{}}}"""
        val think = Seq(
          """{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}""",
          """{"type":"content_block_stop","index":0}"""
        )
        val refusal =
          """{"type":"message_delta","delta":{"stop_reason":"refusal","stop_details":{"type":"refusal","category":"cyber","explanation":"declined"}},"usage":{"output_tokens":5}}"""
        val bare = """{"type":"message_delta","delta":{"stop_reason":"refusal","stop_details":{"type":"refusal","category":null,"explanation":null}},"usage":{}}"""
        val stop = """{"type":"message_stop"}"""
        for
          a <- decode(AnthropicWire, sse((start +: think) ++ Seq(refusal, stop)*)).flip
          b <- decode(AnthropicWire, sse(start, bare, stop)).flip
        yield assertTrue(
          !a.isTransient,
          a.message.contains("refusal，类别 cyber）：declined"),
          !b.isTransient,
          b.message.contains("refusal）。")
        )
      },
      test("stop_reason=tool_use 却没有工具调用块：暂时性失败（按断流重试），不当一条只有思考的回复") {
        val start = """{"type":"message_start","message":{"model":"m","id":"x","usage":{}}}"""
        val think = Seq(
          """{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}""",
          """{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hm"}}""",
          """{"type":"content_block_stop","index":0}"""
        )
        val toolUse = """{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":717}}"""
        val stop    = """{"type":"message_stop"}"""
        for e <- decode(AnthropicWire, sse((start +: think) ++ Seq(toolUse, stop)*)).flip
        yield assertTrue(e.isTransient, e.message.contains("tool_use"))
      },
      test("事件对不上已有的段：协议错误") {
        for e <- decode(AnthropicWire, sse("""{"type":"content_block_delta","index":3,"delta":{"type":"text_delta","text":"x"}}""")).flip
        yield assertTrue(!e.isTransient, e.message.contains("不合协议"))
      },
      test("空闲超时按两次数据之间算：持续有数据的长回复不超时，卡住的才超时") {
        val whole  = fixture("anthropic-tool-call.sse")
        val pieces = Chunk.fromIterable(whole.grouped(whole.size / 3 + 1).toList)
        for
          slow  <- Models.decode(AnthropicWire, ZStream.fromIterable(pieces).schedule(Schedule.spaced(40.seconds)).flattenChunks, 1.minute, "t").runCollect.fork
          _     <- TestClock.adjust(5.minutes)
          ok    <- slow.join
          stuck <- Models.decode(AnthropicWire, ZStream.fromChunk(pieces.head) ++ ZStream.never, 1.minute, "t").runCollect.flip.fork
          _     <- TestClock.adjust(61.seconds)
          e     <- stuck.join
        yield assertTrue(finished(ok).toolCalls.size == 1, e.isTransient, e.message.contains("没有动静"))
      },
      test("SSE：多行 data、注释、CRLF") {
        val raw = Chunk.fromArray(": comment\r\nevent: a\r\ndata: 1\r\ndata: 2\r\n\r\ndata: x\n\n".getBytes("UTF-8"))
        for events <- ZStream.fromChunk(raw).rechunk(3).via(Sse.decode).runCollect
        yield assertTrue(events == Chunk(SseEvent(Some("a"), "1\n2"), SseEvent(None, "x")))
      }
    ),
    suite("请求体")(
      test("Anthropic：三个缓存断点，不提思考，本协议的思考块原样回传、别家的不发") {
        val own     = obj("type" -> s("thinking"), "thinking" -> s(""), "signature" -> s("sig"))
        val foreign = ReplyPart.Reasoning(Seal(Protocol.OpenAiResponses, obj("type" -> s("reasoning"), "id" -> s("rs_别家"))))
        val req = ModelRequest(
          "说明",
          Chunk(tool, tool.copy(name = "b")),
          Chunk(
            Message.User(Chunk(UserPart.Text("hi"))),
            Message.Assistant(Chunk(ReplyPart.Reasoning(Seal(Protocol.Anthropic, own)), foreign, ReplyPart.Text("查一下"), ReplyPart.ToolCall("c1", "get_weather", "not json"))),
            Message.User(Chunk(UserPart.ToolResult("c1", Chunk(ToolContent.Text("晴")), isError = false), UserPart.Text("")))
          )
        )
        val body = AnthropicWire.body("m", req, None)
        val json = body.toJson
        val assistant = body.at("messages").arr(1).at("content").arr
        assertTrue(
          "cache_control".r.findAllIn(json).size == 3,
          body.at("tools").arr.last.at("cache_control") != Json.Null,
          body.at("messages").arr.last.at("content").arr.last.at("cache_control") != Json.Null,
          assistant.size == 3,
          assistant(0) == own,
          assistant(2).at("input") == Json.Obj(),
          !json.contains("rs_别家"),
          body.at("thinking") == Json.Null,
          body.at("max_tokens").long.contains(AnthropicWire.DefaultMaxTokens.toLong)
        )
      },
      test("Anthropic：历史工具调用参数里重复的键（含嵌套）只发最后一个，免得整个会话 400（#1986）") {
        val args = """{"path":"a","edits":[{"old":"x","old":"y"}],"path":"b"}"""
        val req  = ModelRequest("", Chunk.empty, Chunk(Message.Assistant(Chunk(ReplyPart.ToolCall("c1", "edit_file", args)))))
        val input = AnthropicWire.body("m", req, None).at("messages").arr(0).at("content").arr(0).at("input")
        assertTrue(
          input.toJson == """{"edits":[{"old":"y"}],"path":"b"}"""
        )
      },
      test("OpenAI：工具结果在前、推理项与编号原样回传、别家思考不发、只要以前各轮的推理、带缓存键") {
        val item      = obj("type" -> s("reasoning"), "id" -> s("rs_1"), "summary" -> arr(Nil), "encrypted_content" -> s("enc"))
        val foreign   = ReplyPart.Reasoning(Seal(Protocol.Anthropic, obj("type" -> s("thinking"), "signature" -> s("sig别家"))))
        val call      = ReplyPart.ToolCall("call_1", "get_weather", "{}", Some(Seal(Protocol.OpenAiResponses, obj("id" -> s("fc_1")))))
        val req = ModelRequest(
          "说明",
          Chunk(tool),
          Chunk(
            Message.Assistant(Chunk(ReplyPart.Reasoning(Seal(Protocol.OpenAiResponses, item)), foreign, call)),
            Message.User(Chunk(UserPart.Text("继续"), UserPart.ToolResult("call_1", Chunk(ToolContent.Text("晴")), isError = false)))
          ),
          cacheKey = Some("sess-1")
        )
        val body  = OpenAiResponsesWire.body("m", req, Some(100))
        val input = body.at("input").arr
        assertTrue(
          input.map(i => i.at("type").str.getOrElse("role:" + i.at("role").strOr())) == Chunk("reasoning", "function_call", "function_call_output", "role:user"),
          input(0) == item,
          input(1).at("id").str.contains("fc_1"),
          !body.toJson.contains("sig别家"),
          body.at("reasoning") == obj("context" -> s("all_turns")),
          body.at("include").arr == Chunk(s("reasoning.encrypted_content")),
          body.at("max_output_tokens").long.contains(100L),
          body.at("prompt_cache_key").str.contains("sess-1"),
          OpenAiResponsesWire.body("m", req.copy(cacheKey = None), None).at("prompt_cache_key") == Json.Null
        )
      }
    ),
    suite("图片")(
      test("小图原样交回，类型按内容") {
        val data = png(100, 50)
        assertTrue(ImageFit.fit(data) == Right(ImageFit.Fitted.AsIs(ImageFit.Tile("image/png", data))))
      },
      test("长截图切段，每段缩进框里") {
        ImageFit.fit(png(1080, 11499)) match
          case Right(ImageFit.Fitted.Reworked(tiles, note)) =>
            val first = ImageIO.read(java.io.ByteArrayInputStream(tiles.head.data.toArray))
            assertTrue(tiles.size == 6, note.contains("切成 6 段"), first.getWidth <= ImageFit.Box, first.getHeight <= ImageFit.Box)
          case other => assertNever(s"$other")
      },
      test("按 EXIF 方向转正：左上角的点转到对的位置，宽高按需对调") {
        // 3x2 的图，左上角 (0,0) 标红
        val img = BufferedImage(3, 2, BufferedImage.TYPE_INT_ARGB)
        img.setRGB(0, 0, 0xffff0000)
        def red(o: Int) =
          val r = ImageFit.orient(img, o)
          (r.getWidth, r.getHeight, (for x <- 0 until r.getWidth; y <- 0 until r.getHeight if r.getRGB(x, y) == 0xffff0000 yield (x, y)).toList)
        assertTrue(
          red(1) == (3, 2, List((0, 0))),
          red(2) == (3, 2, List((2, 0))),
          red(3) == (3, 2, List((2, 1))),
          red(4) == (3, 2, List((0, 1))),
          red(5) == (2, 3, List((0, 0))),
          red(6) == (2, 3, List((1, 0))),
          red(7) == (2, 3, List((1, 2))),
          red(8) == (2, 3, List((0, 2)))
        )
      },
      test("大图整张缩小一次") {
        ImageFit.fit(png(3000, 2000)) match
          case Right(ImageFit.Fitted.Reworked(tiles, note)) => assertTrue(tiles.size == 1, note.contains("1568x1045"))
          case other                                        => assertNever(s"$other")
      },
      test("坏图换成说明，不让请求失败；超过张数上限的较早图片换成说明") {
        val msgs = Chunk(
          Message.User(Chunk(UserPart.Image("image/png", Chunk.fromArray("not an image".getBytes)))),
          Message.User(Chunk(UserPart.Image("image/png", png(10, 10)))),
          Message.User(Chunk(UserPart.ToolResult("c", Chunk(ToolContent.Image("image/png", png(10, 10))), isError = false)))
        )
        val out = ImagePrep.prepare(msgs, Some(1))
        val texts = out.flatMap {
          case Message.User(ps) => ps.flatMap {
              case UserPart.Text(t)              => Chunk(t)
              case UserPart.ToolResult(_, cs, _) => cs.collect { case ToolContent.Text(t) => t }
              case _                             => Chunk.empty
            }
          case _ => Chunk.empty
        }
        val images = out.flatMap {
          case Message.User(ps) => ps.flatMap {
              case i: UserPart.Image             => Chunk(i)
              case UserPart.ToolResult(_, cs, _) => cs.collect { case i: ToolContent.Image => i }
              case _                             => Chunk.empty
            }
          case _ => Chunk.empty
        }
        assertTrue(images.size == 1, texts.exists(_.contains("发不了")), texts.exists(_.contains("张数上限")))
      }
    ),
    suite("服务商")(
      test("按服务商限并发：名额占到流结束；请求带鉴权与协议头") {
        val settings = ModelSettings(ModelRef("p", "m"), Map("p" -> ProviderSettings(Protocol.Anthropic, "https://example.test/", "k", maxConcurrency = 1)))
        for
          gate    <- Promise.make[Nothing, Unit]
          started <- Ref.make(0)
          seen    <- Ref.make(Chunk.empty[Request])
          http = new OutboundHttp:
                   def send(req: Request) = ZIO.dieMessage("unused")
                   def exchange(req: Request) = open(req)
                   def open(req: Request) =
                     seen.update(_ :+ req) *> started.update(_ + 1) *>
                       ZIO.succeed(Response(body = Body.fromStreamChunked(ZStream.fromZIO(gate.await).drain ++ ZStream.fromChunk(fixture("anthropic-tool-call.sse")))))
          models <- Models.layer.build.provideSomeLayer[Scope](ZLayer.succeed(settings) ++ ZLayer.succeed(http)).map(_.get[Models])
          req     = ModelRequest("s", Chunk.empty, Chunk(Message.User(Chunk(UserPart.Text("hi")))))
          f1     <- models.request(ModelRef("p", "m"), req).runCollect.fork
          f2     <- models.request(ModelRef("p", "m"), req).runCollect.fork
          _      <- ZIO.sleep(200.millis)
          before <- started.get
          _      <- gate.succeed(())
          r1     <- f1.join
          r2     <- f2.join
          after  <- started.get
          reqs   <- seen.get
        yield assertTrue(
          models.problem("p:any").isEmpty,
          models.problem("q:any").exists(_.contains("没有配置服务商 q")),
          models.problem("nocolon").exists(_.contains("<服务商>:<模型名>")),
          before == 1,
          after == 2,
          finished(r1).toolCalls.size == 1,
          finished(r2).toolCalls.size == 1,
          reqs.head.url.encode == "https://example.test/v1/messages",
          reqs.head.rawHeader("x-api-key").contains("k"),
          reqs.head.rawHeader("anthropic-version").contains(AnthropicWire.ApiVersion)
        )
      } @@ TestAspect.withLiveClock,
      test("配置校验：默认模型的服务商要存在，并发至少 1") {
        val p = ProviderSettings(Protocol.OpenAiResponses, "https://x", "k", maxConcurrency = 0)
        val r = ModelSettings.validate(ModelSettings(ModelRef("q", "m"), Map("p" -> p)))
        assertTrue(r.left.exists(m => m.contains("max_concurrency") && m.contains("默认模型")), !p.toString.contains("k)"))
      }
    ),
    suite("写错的模型名找相近的")(
      test("按叫法（没有服务商、版本号连写）找到各服务商的完整写法") {
        val catalog = List(
          ModelRef("strata-openai", "gpt-6.3-astra"),
          ModelRef("openai", "gpt-6.3-astra"),
          ModelRef("openai", "gpt-6.3"),
          ModelRef("claude", "claude-opus-5-5"),
          ModelRef("claude", "claude-opus-5"),
          ModelRef("claude", "claude-opus-4-5-20251101"),
          ModelRef("strata", "fable-5.2")
        )
        assertTrue(
          ModelRef.near("astra6.3", catalog) == List(ModelRef("openai", "gpt-6.3-astra"), ModelRef("strata-openai", "gpt-6.3-astra")),
          ModelRef.near("astra:astra6.3", catalog) == List(ModelRef("openai", "gpt-6.3-astra"), ModelRef("strata-openai", "gpt-6.3-astra")),
          ModelRef.near("claude:opus5.5", catalog) == List(ModelRef("claude", "claude-opus-5-5")),
          ModelRef.near("x:fable5.2", catalog) == List(ModelRef("strata", "fable-5.2"))
        )
      },
      test("只有数字对得上、或什么都对不上：不给候选") {
        val catalog = List(ModelRef("openai", "gpt-6.3"), ModelRef("claude", "claude-opus-5-5"))
        assertTrue(ModelRef.near("nope:x6.3", catalog).isEmpty, ModelRef.near("ghost", catalog).isEmpty)
      },
      test("check：服务商对、模型名不在列表里拒绝并列出相近的完整写法（#2630 建 agent 写成 openai:astra6.3），列表查不到时只按服务商放行") {
        def fake(lists: Map[String, IO[AppError, Chunk[String]]]): Models = new Models:
          val defaultModel                                = ModelRef("claude", "claude-opus-5-5")
          val providers                                   = Chunk.fromIterable(lists.keys.toList.sorted)
          def problem(model: String)                      =
            ModelRef.parse(model).left.toOption.orElse(Option.unless(lists.contains(model.takeWhile(_ != ':')))("没有配置这个服务商"))
          def request(model: ModelRef, req: ModelRequest) = ZStream.empty: ZStream[Any, AppError, ReplyEvent]
          def listModels(provider: String)                = lists(provider)
        val ok = fake(
          Map(
            "openai"        -> ZIO.succeed(Chunk("gpt-6.3")),
            "strata-openai" -> ZIO.succeed(Chunk("gpt-6.3-astra")),
            "claude"        -> ZIO.fail(AppError.Unavailable("超时"))
          )
        )
        for
          wrong   <- ok.check("openai:astra6.3").flip
          noProv  <- ok.check("x:astra6.3").flip
          right   <- ok.check("strata-openai:gpt-6.3-astra")
          offline <- ok.check("claude:whatever")
        yield assertTrue(
          wrong.contains("服务商 openai 没有模型 astra6.3") && wrong.contains("名字相近的：strata-openai:gpt-6.3-astra"),
          noProv.contains("没有配置这个服务商") && noProv.contains("strata-openai:gpt-6.3-astra"),
          right == ModelRef("strata-openai", "gpt-6.3-astra"),
          offline == ModelRef("claude", "whatever")
        )
      }
    )
  )
