package muliao.sessions

import muliao.contract.*
import muliao.models.llm.*
import muliao.platform.AppError
import muliao.platform.db.Database
import muliao.resources.agents.Agents
import muliao.sessions.TestEnv.*
import zio.*
import zio.test.*

/** 会话与运行的端到端测试：真的库与资源目录，假的模型。 */
object SessionsSpec extends ZIOSpecDefault:
  private def threadName(s: SessionSummary): Option[String] = s.origin match
    case Origin.Thread(_, n) => Some(n.value)
    case _                   => None

  /** 在一套新环境里跑；`f` 拿到假模型、测试工具的探针与数据目录。 */
  private def fresh[A](handler: ModelRequest => Script, settings: SessionSettings = SessionSettings())(
      f: (FakeModels, Probe, Dirs) => ZIO[TestEnv.Env, AppError, A]
  ): IO[AppError, A] =
    for
      d <- dirs
      m <- fakeModels(handler)
      p <- probe
      a <- ZIO.scoped(layer(d, m, settings).build.flatMap(env => (start(p) *> f(m, p, d)).provideEnvironment(env)))
    yield a

  private def sessions = ZIO.service[Sessions]
  private def console  = ZIO.service[SessionConsole]

  def spec = suite("会话与运行")(
    test("普通对话：回答、交回用户、记用量，固定说明跨运行不变") {
      fresh(_ => Script.Say(List(text("你好呀")))) { (m, _, _) =>
        for
          events <- recordEvents
          alice  <- agent("alice")
          id     <- userSession(alice, "你好")
          _      <- idle(id)
          _      <- say(id, "再说一次")
          _      <- eventually("第二次回答")(timeline(id))(_.count(_.kind == "reply") == 2)
          _      <- idle(id)
          tl     <- timeline(id)
          reqs   <- m.requests
          evs    <- eventually("两次交回")(events.get)(_.count(_.isInstanceOf[SessionEvent.Settled]) == 2)
          detail <- console.flatMap(_.detail(id))
        yield assertTrue(
          tl.map(_.kind) == List("context", "letter", "reply", "context", "letter", "reply"),
          tl(2).parts.head.text.contains("你好呀"),
          reqs.size == 2,
          reqs(0).system == reqs(1).system,
          reqs(0).system.contains("agent「alice」"),
          userTexts(reqs(0)).head.startsWith("[本次运行上下文]"),
          userTexts(reqs(0)).head.contains("回答交给：用户"),
          userTexts(reqs(1)).take(2) == userTexts(reqs(0)).take(2), // 前缀不变，命中缓存
          evs.collect { case SessionEvent.Settled(`id`, _, _, Outcome.Answered(a), true) => a } == List("你好呀", "你好呀"),
          detail.usage.input == 200L,
          detail.contextTokens == 100L,
          detail.summary.state == WorkState.Idle
        )
      }
    },
    test("工具调用：并发执行、结果交回模型；敏感参数不进记录") {
      fresh { req =>
        if userTexts(req).exists(_.startsWith("echo:")) then Script.Say(List(text("做完了")))
        else Script.Say(List(call("c1", "echo", """{"text":"a"}"""), call("c2", "echo", """{"text":"b"}"""), call("c3", "keep_secret", """{"value":"s3cr3t"}""")))
      } { (m, p, _) =>
        for
          alice <- agent("alice")
          id    <- userSession(alice, "调工具")
          _     <- eventually("做完")(timeline(id))(_.exists(_.parts.exists(_.text.contains("做完了"))))
          _     <- idle(id)
          tl    <- timeline(id)
          reqs  <- m.requests
          got   <- p.secrets.get
          calls  = tl.flatMap(_.parts.flatMap(_.call))
        yield assertTrue(
          calls.map(_.phaseName) == List("Done", "Done", "Done"),
          calls.flatMap(_.result.map(_.text)).take(2) == List("echo:a", "echo:b"),
          userTexts(reqs(1)).containsSlice(List("echo:a", "echo:b", "收到")),
          got == List("s3cr3t"),
          calls(2).args.contains("[redacted]"),
          !tl.toString.contains("s3cr3t"),
          !reqs(1).toString.contains("s3cr3t")
        )
      }
    },
    test("重启续跑、被打断的调用补结果不重放") {
      for
        d  <- dirs
        p  <- probe
        // 第一次：请求模型卡住时服务停了
        m1 <- fakeModels(_ => Script.Hang(List(text("想到一半"))))
        id <- ZIO.scoped(layer(d, m1).build.flatMap(env =>
                (for
                  _     <- start(p)
                  alice <- agent("alice")
                  id    <- userSession(alice, "开始")
                  _     <- eventually("请求了模型")(m1.requests)(_.nonEmpty)
                yield id).provideEnvironment(env)
              ))
        // 第二次：重启后重新请求，模型要执行 block，block 卡住时服务又停了
        m2 <- fakeModels(_ => Script.Say(List(call("b1", "block", "{}"))))
        _ <- ZIO.scoped(layer(d, m2).build.flatMap(env =>
               (start(p) *> eventually("block 在执行")(timeline(id))(_.exists(_.parts.exists(_.call.exists(_.phaseName == "Running"))))).provideEnvironment(env)
             ))
        // 第三次：被打断的 block 补上结果，不重新执行
        m3 <- fakeModels(req => Script.Say(List(text(s"看到了：${lastUserText(req)}"))))
        tl <- ZIO.scoped(layer(d, m3).build.flatMap(env =>
                (start(p) *> idle(id) *> timeline(id)).provideEnvironment(env)
              ))
        reqs3 <- m3.requests
        reqs2 <- m2.requests
        gateOpen <- p.gate.isDone
      yield assertTrue(
        reqs2.size == 1,
        reqs3.size == 1,
        lastUserText(reqs3.head).contains("被打断"),
        tl.flatMap(_.parts.flatMap(_.call)).map(_.phaseName) == List("Done"),
        tl.last.parts.head.text.exists(_.contains("没有重新执行")),
        !gateOpen
      )
    },
    test("运行做完、收尾前被重启：启动时补收尾，有没有回答去向都补（#1046、#1062）") {
      for
        d <- dirs
        p <- probe
        m <- fakeModels(_ => Script.Say(List(text("答完了"))))
        // 第一次：正常做完，再把「待收尾」（和回答去向）写回库，等同「运行已做完、收尾前服务停了」。
        // a 有回答去向（用户在等）；b 没有（如 issue、触发器会话），以前靠内存标记收尾，重启就丢
        ids <- ZIO.scoped(layer(d, m).build.flatMap(env =>
                 (for
                   _     <- start(p)
                   alice <- agent("alice")
                   a     <- userSession(alice, "问")
                   b     <- userSession(alice, "也问")
                   _     <- idle(a) *> idle(b)
                   _ <- ZIO.serviceWithZIO[Database](_.write(
                          store.Repo.setPendingReply(a, """[{"User":{}}]""") *> store.Repo.setSettleDue(a, true) *> store.Repo.setSettleDue(b, true)
                        ))
                 yield (a, b)).provideEnvironment(env)
               ))
        (a, b) = ids
        // 第二次：启动后补收尾，不再请求模型
        r <- ZIO.scoped(layer(d, m).build.flatMap(env =>
               (for
                 events <- recordEvents
                 _      <- start(p)
                 evs <- eventually("补收尾")(events.get)(es =>
                          es.exists {
                            case SessionEvent.Settled(`a`, _, _, Outcome.Answered("答完了"), true) => true
                            case _                                                             => false
                          } && es.exists {
                            case SessionEvent.Settled(`b`, _, _, Outcome.Answered("答完了"), false) => true
                            case _                                                              => false
                          }
                        )
                 ia <- ZIO.serviceWithZIO[Sessions](_.info(a))
                 ib <- ZIO.serviceWithZIO[Sessions](_.info(b))
               yield (ia, ib, evs)).provideEnvironment(env)
             ))
        (ia, ib, evs) = r
        reqs <- m.requests
      yield assertTrue(ia.pendingReply.isEmpty, !ia.settleDue, !ib.settleDue, evs.count(_.isInstanceOf[SessionEvent.Settled]) == 2, reqs.size == 2)
    },
    test("提问与回答；等批准、批准后执行") {
      fresh { req =>
        val last = lastUserText(req)
        if last.startsWith("用户的回答") then Script.Say(List(call("a1", "approve_me", "{}")))
        else if last.startsWith("批准后执行了") then Script.Say(List(text("都好了")))
        else Script.Say(List(call("q1", "ask_user", """{"questions":[{"question":"选哪个？","header":"方案","options":[{"label":"A"},{"label":"B"}]}]}""")))
      } { (_, p, _) =>
        for
          events <- recordEvents
          alice  <- agent("alice")
          id     <- userSession(alice, "帮我选")
          _      <- eventually("等提问")(stateOf(id))(_ == WorkState.Waiting)
          d1     <- console.flatMap(_.detail(id))
          q       = d1.pending.head
          w1     <- console.flatMap(_.awaiting)
          _      <- console.flatMap(_.answer(id, CallKey(q.entry, q.call), AnswerIn.Answers(List("A"))))
          d2     <- eventually("等批准")(console.flatMap(_.detail(id)))(_.pending.exists(_.pending match
            case PendingView.User(UserAsk.Approval(_)) => true
            case _                                     => false))
          a       = d2.pending.head
          w2     <- console.flatMap(_.awaiting)
          _      <- console.flatMap(_.answer(id, CallKey(a.entry, a.call), AnswerIn.Decision(approved = true, always = true)))
          _      <- eventually("回答完")(timeline(id))(_.exists(_.parts.exists(_.text.contains("都好了"))))
          _      <- idle(id)
          tl     <- timeline(id)
          w3     <- console.flatMap(_.awaiting)
          ok     <- p.approvals.get
          evs    <- events.get
        yield assertTrue(
          q.pending match
            case PendingView.User(UserAsk.Question(qs)) => qs.head.options.map(_.label) == List("A", "B")
            case _                                       => false
          ,
          tl.flatMap(_.parts.flatMap(_.call)).flatMap(_.result.map(_.text)).head.contains("方案（选哪个？）：A"),
          ok == List(true),
          evs.collect { case SessionEvent.NeedsUser(`id`, _, _, true) => 1 }.size == 2,
          // 跨会话的待办与会话详情里在等的一致，带上会话与 agent
          w1.map(w => (w.session, w.agent, w.entry, w.call.id, PendingView.User(w.ask))) == List((id, alice, q.entry, q.call, q.pending)),
          w2.map(w => (w.session, w.entry, w.call.id, w.call.name)) == List((id, a.entry, a.call, "approve_me")),
          w3.isEmpty
        )
      }
    },
    test("request_secret：填写卡填的值存进 vault、不进会话记录；不提供；名字不合法直接报错（#2803）") {
      val value = "s3cr3t-Value-42"
      val ask   = """{"key":"API_TOKEN","description":"Etherscan 的 API key","usage":"scripts"}"""
      fresh { req =>
        val last = lastUserText(req)
        if last.contains("已存进 vault") then Script.Say(List(call("s2", "request_secret", """{"key":"OTHER_TOKEN","description":"另一个"}""")))
        else if last.contains("不提供") then Script.Say(List(call("s3", "request_secret", """{"key":"bad-name","description":"x"}""")))
        else if last.contains("不合法") then Script.Say(List(text("都好了")))
        else Script.Say(List(call("s1", "request_secret", ask)))
      } { (m, _, _) =>
        for
          events <- recordEvents
          alice  <- agent("alice")
          id     <- userSession(alice, "配一下 key")
          d1     <- eventually("等填写")(console.flatMap(_.detail(id)))(_.pending.nonEmpty)
          s       = d1.pending.head
          w1     <- console.flatMap(_.awaiting)
          // 种类不对、范围不对的都不收，调用照旧在等
          bad1   <- console.flatMap(_.answer(id, CallKey(s.entry, s.call), AnswerIn.Answers(List("x")))).either
          bad2   <- console.flatMap(_.answer(id, CallKey(s.entry, s.call), AnswerIn.Secret(SecretValue.Server(value, SecretShape.Opaque(RevealScope.Shell))))).either
          bad3   <- console.flatMap(_.answer(id, CallKey(s.entry, s.call), AnswerIn.Secret(SecretValue.Plain(value, RevealScope.Scripts)))).either
          _      <- console.flatMap(_.answer(id, CallKey(s.entry, s.call), AnswerIn.Secret(SecretValue.Server(value, SecretShape.Opaque(RevealScope.Scripts)))))
          d2     <- eventually("等第二张卡")(console.flatMap(_.detail(id)))(_.pending.exists(_.call != s.call))
          o       = d2.pending.head
          _      <- console.flatMap(_.answer(id, CallKey(o.entry, o.call), AnswerIn.Decision(approved = false, always = false)))
          _      <- eventually("回答完")(timeline(id))(_.exists(_.parts.exists(_.text.contains("都好了"))))
          _      <- idle(id)
          got    <- ZIO.serviceWithZIO[muliao.resources.vault.Vault](
                      _.reveal(alice, List("API_TOKEN"), muliao.resources.vault.SecretUse.Script, AskPurpose(AskOrigin.Background, "测试"))
                    )
          other  <- ZIO.serviceWithZIO[muliao.resources.vault.Vault](_.requestable(alice, "OTHER_TOKEN"))
          tl     <- timeline(id)
          reqs   <- m.requests
          evs    <- events.get
          results = tl.flatMap(_.parts.flatMap(_.call)).flatMap(_.result.map(_.text))
        yield assertTrue(
          s.pending == PendingView.User(UserAsk.Secret("API_TOKEN", "Etherscan 的 API key", RevealScope.Scripts, false)),
          w1.map(_.ask) == List(UserAsk.Secret("API_TOKEN", "Etherscan 的 API key", RevealScope.Scripts, false)),
          bad1.isLeft, bad2.isLeft, bad3.isLeft,
          got == Map("API_TOKEN" -> value),
          other.isEmpty,
          results.exists(_.contains("已存进 vault 的 secret API_TOKEN")),
          results.exists(_.contains("不提供 secret OTHER_TOKEN")),
          results.exists(_.contains("不合法")),
          // 值不在时间线、也没发给模型
          !tl.toString.contains(value),
          !reqs.toString.contains(value),
          evs.collect { case SessionEvent.NeedsUser(`id`, _, _: UserNeed.Secret, true) => 1 }.size == 2
        )
      }
    },
    test("等批准、等回答时来了新信：取消挂着的调用，文字不说成用户发的（#1428）") {
      fresh { req =>
        val texts = userTexts(req)
        if texts.exists(_.contains("新信")) then Script.Say(List(text("知道了")))
        else if texts.exists(_.contains("要批准")) then Script.Say(List(call("a1", "approve_me", "{}")))
        else Script.Say(List(call("q1", "ask_user", """{"questions":[{"question":"?","header":"h","options":[{"label":"A"},{"label":"B"}]}]}""")))
      } { (_, p, _) =>
        def cancelled(alice: AgentId, text: String) =
          for
            id    <- userSession(alice, text)
            _     <- eventually("挂起")(stateOf(id))(_ == WorkState.Waiting)
            _     <- say(id, "新信")
            _     <- eventually("回答完")(timeline(id))(_.exists(_.parts.exists(_.text.contains("知道了"))))
            _     <- idle(id)
            tl    <- timeline(id)
          yield tl.flatMap(_.parts.flatMap(_.call)).flatMap(_.result.map(_.text))
        for
          alice    <- agent("alice")
          approval <- cancelled(alice, "要批准")
          question <- cancelled(alice, "帮我选")
          ok       <- p.approvals.get
        yield assertTrue(
          approval == List(Driver.approvalDeclined),
          question == List(Driver.questionDeclined),
          ok.isEmpty
        )
      }
    },
    test("ask_user 只在用户在等时可用") {
      fresh { req =>
        if userTexts(req).exists(_.contains("ask_user 用不了")) then Script.Say(List(text("那我自己定")))
        else Script.Say(List(call("q1", "ask_user", """{"questions":[{"question":"?","header":"h","options":[{"label":"A"},{"label":"B"}]}]}""")))
      } { (_, _, _) =>
        for
          alice <- agent("alice")
          d <- sessions.flatMap(_.deliver(Address.Fresh(alice, Origin.Trigger(TriggerName.wrap("daily")), "daily"), Letter(Source.Trigger(TriggerName.wrap("daily")), "跑一下")))
          id = d.get.session
          _  <- idle(id)
          tl <- timeline(id)
        yield assertTrue(tl.flatMap(_.parts.flatMap(_.call)).head.result.exists(_.isError), tl.last.parts.head.text.contains("那我自己定"))
      }
    },
    test("委派：推给用户、交回发起方、等回答") {
      fresh { req =>
        val last = lastUserText(req)
        if isAgent(req, "bob") then Script.Say(List(text(s"bob 答：${last.linesIterator.toList.last}")))
        else if last.startsWith("[委派回报]") then Script.Say(List(text("收到回报")))
        else if last.startsWith("bob 答：") then Script.Say(List(text(s"alice 转述：$last")))
        else if last == "通知" then Script.Say(List(call("d1", "delegate_task", """{"agent":"bob","task":"任务一","thread":"t1"}""")))
        else if last == "回报" then Script.Say(List(call("d2", "delegate_task", """{"agent":"bob","task":"任务二","thread":"t2","report_back":true}""")))
        else if last == "等" then Script.Say(List(call("d3", "ask_agent", """{"agent":"bob","message":"任务三","thread":"t3"}""")))
        else Script.Say(List(text("好")))
      } { (_, _, _) =>
        for
          events <- recordEvents
          alice  <- agent("alice")
          _      <- agent("bob")
          // 1. 不回报：回答推给用户
          id1 <- userSession(alice, "通知")
          t1  <- eventually("thread t1")(console.flatMap(_.list(None, None, None, 50)))(_.items.exists(threadName(_).contains("t1"))).map(_.items.find(threadName(_).contains("t1")).get.id)
          _   <- idle(t1) *> idle(id1)
          e1  <- eventually("t1 交回用户")(events.get)(_.exists {
                   case SessionEvent.Settled(`t1`, _, _, Outcome.Answered(a), true) => a == "bob 答：任务一"
                   case _                                                         => false
                 })
          // 2. 回报：交回发起方，期间发起方在等
          id2 <- userSession(alice, "回报")
          _   <- eventually("alice 回报后回答")(timeline(id2))(_.exists(_.parts.exists(_.text.contains("收到回报"))))
          _   <- idle(id2)
          tl2 <- timeline(id2)
          // 3. 等回答：bob 的回答就是调用的结果
          id3 <- userSession(alice, "等")
          _   <- eventually("alice 转述")(timeline(id3))(_.exists(_.parts.exists(_.text.exists(_.startsWith("alice 转述")))))
          _   <- idle(id3)
          tl3 <- timeline(id3)
          threads <- console.flatMap(_.list(None, None, None, 50)).map(_.items.filter(_.origin.kind == OriginKind.Thread))
          d1      <- console.flatMap(_.detail(id1))
        yield assertTrue(
          d1.threads.map(threadName(_).get) == List("t1"),
          tl2.exists(i => i.source.contains("EVENT") && i.text.exists(_.contains("bob 答：任务二"))),
          tl3.flatMap(_.parts.flatMap(_.call)).head.result.map(_.text).contains("bob 答：任务三"),
          tl3.last.parts.head.text.contains("alice 转述：bob 答：任务三"),
          threads.map(threadName(_).get).sorted == List("t1", "t2", "t3"),
          threads.forall(_.state == WorkState.Idle)
        )
      }
    },
    test("会话级模型：委派开 thread 时定死模型，同名 thread 换模型被拒，没有的服务商或模型名被拒并列出可用名和全部服务商里名字相近的（#2399），查不到列表时放行（#2031）") {
      fresh { req =>
        val last = lastUserText(req)
        def delegate(id: String, model: String, thread: String = "r1") =
          Script.Say(List(call(id, "delegate_task", s"""{"agent":"bob","task":"审一下","thread":"$thread","model":"$model"}""")))
        if isAgent(req, "bob") then Script.Say(List(text("bob 审完")))
        else if last == "开" then delegate("m1", "fake:other")
        else if last == "换" then delegate("m2", "fake:m")
        else if last == "坏" then delegate("m3", "nope:x")
        else if last == "相近" then delegate("m6", "other2", "r4")
        else if last == "错名" then delegate("m4", "fake:ghost", "r2")
        else if last == "查不到" then delegate("m5", "fake:ghost", "r3")
        else Script.Say(List(text("好")))
      } { (fm, _, _) =>
        for
          alice <- agent("alice")
          _     <- agent("bob")
          id    <- userSession(alice, "开")
          r1    <- eventually("thread r1")(console.flatMap(_.list(None, None, None, 50)))(_.items.exists(threadName(_).contains("r1")))
                     .map(_.items.find(threadName(_).contains("r1")).get)
          _     <- idle(r1.id) *> idle(id)
          tlR1  <- timeline(r1.id)
          tlOwn <- timeline(id)
          _     <- say(id, "换") *> idle(id)
          _     <- say(id, "坏") *> idle(id)
          _     <- say(id, "相近") *> idle(id)
          _     <- say(id, "错名") *> idle(id)
          _     <- ZIO.succeed { fm.listed = ZIO.fail(AppError.Unavailable("查模型列表超时")) }
          _     <- say(id, "查不到") *> idle(id)
          calls <- timeline(id).map(_.flatMap(_.parts.flatMap(_.call)))
          sumOwn <- console.flatMap(_.detail(id)).map(_.summary)
        yield
          def replyModels(tl: List[TimelineItem]) = tl.map(_.entry).collect { case EntryView.Reply(_, m, _, _) => m }.distinct
          assertTrue(
            r1.model.contains("fake:other"),
            replyModels(tlR1) == List("fake:other"),
            replyModels(tlOwn) == List("fake:m"),
            sumOwn.model.isEmpty,
            calls.size == 6,
            calls(1).result.exists(r => r.isError && r.text.contains("fake:m") && r.text.contains("换个 thread 名")),
            calls(2).result.exists(r => r.isError && r.text.contains("nope:x") && !r.text.contains("相近")),
            calls(3).result.exists(r => r.isError && r.text.contains("other2 用不了") && r.text.contains("名字相近的：fake:other") && !r.text.contains("fake:m")),
            calls(4).result.exists(r => r.isError && r.text.contains("没有模型 ghost") && r.text.contains("m、other") && !r.text.contains("相近")),
            calls(5).result.exists(r => !r.isError && r.text.contains("r3"))
          )
      }
    },
    test("停止：保存已生成的部分，逐层停下 thread，丢弃排队的信；自己空闲、开出的 thread 还在跑的也停（#2486）") {
      fresh { req =>
        if isAgent(req, "bob") then Script.Hang(List(text("bob 想到一半")))
        else if lastUserText(req) == "等 bob" then Script.Say(List(call("d1", "ask_agent", """{"agent":"bob","message":"慢慢做","thread":"slow"}""")))
        else if lastUserText(req) == "派了不等" then Script.Say(List(call("d3", "delegate_task", """{"agent":"bob","task":"慢慢做","thread":"free"}""")))
        else if userTexts(req).contains("派了不等") then Script.Say(List(text("派出去了")))
        else Script.Hang(List(text("写到一半")))
      } { (_, _, _) =>
        for
          alice <- agent("alice")
          _     <- agent("bob")
          // 生成到一半停
          id1 <- userSession(alice, "写")
          _   <- eventually("开始生成")(console.flatMap(s => ZIO.scoped(s.subscribe(id1).map(_._1))))(_.exists(_.nonEmpty))
          _   <- say(id1, "排队的")
          _   <- sessions.flatMap(_.stop(List(id1)))
          s1  <- stateOf(id1)
          tl1 <- timeline(id1)
          d1  <- console.flatMap(_.detail(id1))
          // 等别人回答时停：thread 一并停下
          id2 <- userSession(alice, "等 bob")
          th  <- eventually("bob 的 thread 在跑")(console.flatMap(_.list(None, None, None, 50)))(_.items.exists(i => threadName(i).contains("slow") && i.state == WorkState.Running))
                   .map(_.items.find(threadName(_).contains("slow")).get.id)
          _   <- eventually("alice 在等")(stateOf(id2))(_ == WorkState.Waiting)
          _   <- sessions.flatMap(_.stop(List(id2)))
          s2  <- stateOf(id2)
          st  <- idle(th)
          tl2 <- timeline(id2)
          tlt <- timeline(th)
          // 发起方已空闲、不等回报的 thread 还在跑：停发起方把 thread 一并停下，发起方不被「被停止」唤醒
          id3 <- userSession(alice, "派了不等")
          th3 <- eventually("free 在跑")(console.flatMap(_.list(None, None, None, 50)))(_.items.exists(i => threadName(i).contains("free") && i.state == WorkState.Running))
                   .map(_.items.find(threadName(_).contains("free")).get.id)
          _   <- idle(id3)
          _   <- sessions.flatMap(_.stop(List(id3)))
          s3t <- idle(th3)
          _   <- Clock.sleep(300.millis)
          s3  <- stateOf(id3)
          tl3 <- timeline(id3)
          tl3t <- timeline(th3)
        yield assertTrue(
          s1 == WorkState.Idle,
          tl1.exists(i => i.kind == "reply" && i.interrupted && i.parts.head.text.contains("写到一半")),
          tl1.last.noticeKind.contains("Stopped"),
          d1.queued.isEmpty,
          d1.status == SessionStatus.Idle,
          s2 == WorkState.Idle,
          st == WorkState.Idle,
          tl2.flatMap(_.parts.flatMap(_.call)).head.result.exists(r => r.isError && r.text.contains("被停止")),
          tlt.exists(i => i.interrupted && i.parts.head.text.contains("bob 想到一半")),
          s3t == WorkState.Idle,
          s3 == WorkState.Idle,
          tl3.last.noticeKind.contains("Stopped"),
          tl3t.exists(i => i.interrupted && i.parts.head.text.contains("bob 想到一半"))
        )
      }
    },
    test("运行中插话：信被取走时会话页收到 Changed（#886）") {
      fresh(req => if lastUserText(req) == "开工" then Script.Say(List(call("b1", "block", "{}"))) else Script.Hang()) { (_, p, _) =>
        for
          alice <- agent("alice")
          id    <- userSession(alice, "开工")
          _     <- eventually("block 在执行")(timeline(id))(_.exists(_.parts.exists(_.call.exists(_.phaseName == "Running"))))
          _     <- say(id, "插话")
          evs <- console.flatMap(s =>
                   ZIO.scoped(s.subscribe(id).flatMap { (_, stream) =>
                     for
                       f   <- stream.takeUntil(_ == LiveEvent.Begin).runCollect.fork
                       _   <- p.gate.succeed(())
                       evs <- f.join
                     yield evs
                   })
                 )
          tl <- timeline(id)
        yield assertTrue(
          // 调用结束一次、下一步请求模型前取走插话一次（没修时只有前一次）
          evs.count(_ == LiveEvent.Changed) >= 2,
          tl.exists(i => i.kind == "letter" && i.toString.contains("插话"))
        )
      }
    },
    test("压缩：超过阈值总结较早的部分，之后带摘要和最近几步；原文保留") {
      fresh(
        req =>
          if lastUserText(req).startsWith("[平台请求：压缩上下文]") then Script.Say(List(text("摘要：前面聊了一和二")), Usage(50, 5, 0, 0))
          else Script.Say(List(text(s"回：${lastUserText(req)}")), Usage(1000, 10, 0, 0)),
        SessionSettings(compactionThresholdTokens = 500, keepRecentSteps = 1)
      ) { (m, _, _) =>
        for
          alice <- agent("alice")
          id    <- userSession(alice, "一")
          _     <- idle(id)
          _     <- say(id, "二") *> eventually("二")(timeline(id))(_.count(_.kind == "reply") == 2) *> idle(id)
          _     <- say(id, "三") *> eventually("三")(timeline(id))(_.count(_.kind == "reply") == 3) *> idle(id)
          reqs  <- m.requests
          tl    <- timeline(id)
          last   = reqs.last
          // 再手动压缩一次
          done  <- console.flatMap(_.compact(id))
          tl2   <- timeline(id)
        yield assertTrue(
          reqs.size == 4, // 一、二、压缩、三
          userTexts(reqs(2)).last.startsWith("[平台请求：压缩上下文]"),
          userTexts(last).head.contains("摘要：前面聊了一和二"),
          userTexts(last).head.contains("【用户原话 1】\n一\n\n【用户原话 2】\n二"), // 用户原话由平台原样附在摘要后
          !userTexts(last).tail.exists(_.contains("一")),                     // 压缩点之前的原文不再单独发
          userTexts(last).contains("三"),
          tl.count(_.kind == "compaction") == 1,
          tl.exists(i => i.kind == "letter" && i.text.contains("一")),
          done,
          tl2.count(_.kind == "compaction") == 2
        )
      }
    },
    test("压缩：同一次运行压缩后仍超阈值，不再每步都压") {
      val steps = new java.util.concurrent.atomic.AtomicInteger(0)
      fresh(
        req =>
          if lastUserText(req).startsWith("[平台请求：压缩上下文]") then Script.Say(List(text("摘要")), Usage(50, 5, 0, 0))
          else if steps.incrementAndGet() <= 5 then Script.Say(List(call(s"e${steps.get}", "echo", """{"text":"x"}""")), Usage(1000, 10, 0, 0))
          else Script.Say(List(text("完")), Usage(1000, 10, 0, 0)),
        SessionSettings(compactionThresholdTokens = 500, keepRecentSteps = 1)
      ) { (m, _, _) =>
        for
          alice <- agent("alice")
          id    <- userSession(alice, "开始")
          _     <- eventually("完")(timeline(id))(_.exists(_.parts.exists(_.text.contains("完"))))
          _     <- idle(id)
          reqs  <- m.requests
          tl    <- timeline(id)
        yield assertTrue(
          reqs.count(r => lastUserText(r).startsWith("[平台请求：压缩上下文]")) == 1,
          tl.count(_.kind == "compaction") == 1,
          tl.count(_.kind == "reply") == 6
        )
      }
    },
    test("压缩分批：每批不超过字符上限，至少一步；保留最近几步") {
      val noFiles = ModelView.Attachments(Map.empty, Map.empty, s => java.nio.file.Path.of(s))
      def reply(id: Long, chars: Int) = Entry(id, None, EntryBody.Reply(Chunk(text("x" * chars)), "m", Usage(0, 0, 0, 0), None, false), 0L, 0L)
      val entries = List(Entry(1L, None, EntryBody.Context("c" * 10), 0L, 0L), reply(2L, 100), reply(3L, 100), reply(4L, 100), reply(5L, 100), reply(6L, 100))
      val w       = Window(None, entries, Map.empty, noFiles)
      assertTrue(
        Compaction.plan(w, 1, 1000000L).contains(Compaction.Batch(6L, false)), // 全部放得下：一次切到保留窗口
        Compaction.plan(w, 1, 215L).contains(Compaction.Batch(4L, true)),      // 10+100+100 放得下，再加一步就超
        Compaction.plan(w, 1, 5L).contains(Compaction.Batch(3L, true)),        // 一步都放不下也至少压一步
        Compaction.plan(w, 2, 1000000L).contains(Compaction.Batch(5L, false)),
        Compaction.plan(w.copy(summary = Some(ModelView.Summary("s" * 200, Nil, 0))), 1, 215L).contains(Compaction.Batch(3L, true)),
        Compaction.plan(w.copy(entries = entries.take(2)), 1, 1000L).isEmpty
      )
    },
    test("压缩后的摘要原样带上压缩点之前用户亲手发的消息：别的来源不带，单条截断，总量从最近的往前取") {
      val each    = ModelView.saidCharsEach
      val earlier = List(
        Letter(Source.User, "最早的目标"),
        Letter(Source.Trigger(TriggerName.wrap("daily")), "定时任务的话"),
        Letter(Source.User, "😀" * (each + 10)), // 按字符截断，不切开 emoji
        Letter(Source.User, "  ")
      )
      val entries = List(Entry(5L, None, EntryBody.Compaction("摘要", 6L), 0L, 0L), Entry(6L, None, EntryBody.Mail(Letter(Source.User, "压缩点之后")), 0L, 0L))
      val cut     = ModelView.window(entries, earlier)
      val full    = (1 to 20).map(i => Letter(Source.User, s"$i" + "x" * (each - 10))).toList
      val many    = ModelView.window(entries, full)
      val kept    = many.summary.map(_.said).getOrElse(Nil)
      assertTrue(
        cut.summary.map(_.said).contains(List("最早的目标", "😀" * each + "…（后略）")),
        cut.summary.map(_.omitted).contains(0),
        cut.entries.map(_.id) == List(6L),
        cut.summary.exists(s => ModelView.summaryText(s).contains("【用户原话 1】\n最早的目标")),
        !cut.summary.exists(s => ModelView.summaryText(s).contains("定时任务的话")),
        kept.nonEmpty && kept.size < full.size && kept == full.map(_.text).takeRight(kept.size), // 从最近的往前取，按先后排
        kept.map(_.length).sum <= ModelView.saidCharsTotal,
        many.summary.map(_.omitted).contains(full.size - kept.size),
        many.summary.exists(s => ModelView.summaryText(s).contains(s"更早的 ${full.size - kept.size} 条没带上")),
        ModelView.window(entries.drop(1), earlier).summary.isEmpty
      )
    },
    test("删除：忙时拒绝；thread 保留；删 agent 前会话要空闲") {
      fresh { req =>
        if isAgent(req, "bob") then Script.Say(List(text("bob 好了")))
        else if lastUserText(req) == "卡住" then Script.Hang()
        else if lastUserText(req) == "派活" then Script.Say(List(call("d1", "delegate_task", """{"agent":"bob","task":"活","thread":"keep"}""")))
        else Script.Say(List(text("好")))
      } { (_, _, _) =>
        for
          alice <- agent("alice")
          _     <- agent("bob")
          id    <- userSession(alice, "卡住")
          _     <- eventually("在跑")(stateOf(id))(_ == WorkState.Running)
          busy  <- console.flatMap(_.delete(id)).either
          agentBusy <- ZIO.serviceWithZIO[Agents](_.delete(alice)).either
          _     <- sessions.flatMap(_.stop(List(id)))
          _     <- console.flatMap(_.delete(id))
          gone  <- sessions.flatMap(_.info(id)).either
          // 发起会话删了，thread 留下
          id2   <- userSession(alice, "派活")
          th    <- eventually("thread")(console.flatMap(_.list(None, None, None, 50)))(_.items.exists(threadName(_).contains("keep"))).map(_.items.find(threadName(_).contains("keep")).get.id)
          _     <- idle(th) *> idle(id2)
          _     <- console.flatMap(_.delete(id2))
          kept  <- sessions.flatMap(_.info(th))
          // 删 agent：会话一并删掉
          _     <- ZIO.serviceWithZIO[Agents](_.delete(alice))
          left  <- console.flatMap(_.list(Some(alice), None, None, 50))
        yield assertTrue(
          busy.left.exists(_.isInstanceOf[AppError.Domain]),
          agentBusy.isLeft,
          gone.isLeft,
          kept.origin == Origin.Thread(None, ThreadName.wrap("keep")),
          left.items.isEmpty
        )
      }
    },
    test("带回报的委派：心跳检查投回发起方，停下发起方时 thread 一并停下") {
      fresh { req =>
        val last = lastUserText(req)
        if isAgent(req, "bob") then Script.Hang(List(text("bob 在做")))
        else if last.startsWith("[检查]") then Script.Say(List(text("…")))
        else if last == "派" then Script.Say(List(call("d1", "delegate_task", """{"agent":"bob","task":"长活","thread":"long","report_back":true,"heartbeat_seconds":1}""")))
        else Script.Say(List(text("派出去了")))
      } { (_, _, _) =>
        for
          alice <- agent("alice")
          _     <- agent("bob")
          id    <- userSession(alice, "派")
          tl    <- eventually("收到检查")(timeline(id))(_.exists(i => i.checkIn && i.text.exists(_.contains("thread 现在运行中"))))
          _     <- eventually("回到等待")(stateOf(id))(_ == WorkState.Waiting)
          th    <- console.flatMap(_.list(None, None, None, 50)).map(_.items.find(threadName(_).contains("long")).get.id)
          d     <- console.flatMap(_.detail(id))
          _     <- sessions.flatMap(_.stop(List(id)))
          s1    <- stateOf(id)
          s2    <- idle(th)
          d2    <- console.flatMap(_.detail(id))
        yield assertTrue(
          d.waits.map(_.target).collect { case _: WaitTarget.Delegation => true } == List(true),
          d.waits.head.heartbeatSeconds.contains(1),
          s1 == WorkState.Idle,
          s2 == WorkState.Idle,
          d2.waits.isEmpty
        )
      }
    },
    test("wake_me：到点作为事件投回，期间等待中") {
      fresh { req =>
        val last = lastUserText(req)
        if last.startsWith("[唤醒]") then Script.Say(List(text("醒了")))
        else if last == "一秒后叫我" then Script.Say(List(call("w1", "wake_me", """{"after_seconds":1,"note":"看看结果"}""")))
        else Script.Say(List(text("约好了")))
      } { (_, _, _) =>
        for
          alice <- agent("alice")
          id    <- userSession(alice, "一秒后叫我")
          _     <- eventually("等待中")(stateOf(id))(_ == WorkState.Waiting)
          _     <- eventually("醒了")(timeline(id))(_.exists(_.parts.exists(_.text.contains("醒了"))))
          _     <- idle(id)
          tl    <- timeline(id)
        yield assertTrue(tl.exists(i => i.source.contains("EVENT") && i.text.contains("[唤醒] 看看结果")))
      }
    },
    test("模型暂时失败退避重试，最终失败可重试") {
      for
        n <- Ref.make(0)
        r <- fresh(_ => Script.Fail(AppError.External("坏请求"))) { (m, _, _) =>
               for
                 events <- recordEvents
                 alice  <- agent("alice")
                 id     <- userSession(alice, "试试")
                 _      <- eventually("失败")(console.flatMap(_.detail(id)))(_.status match
                             case SessionStatus.Failed(_, _) => true
                             case _                          => false)
                 failed <- eventually("失败通知")(events.get)(_.exists {
                             case SessionEvent.Settled(`id`, _, _, Outcome.Failed(_), true) => true
                             case _                                                     => false
                           })
                 _      <- m.setHandler(_ => Script.Say(List(text("这次好了"))))
                 _      <- console.flatMap(_.retry(id))
                 _      <- eventually("重试成功")(timeline(id))(_.exists(_.parts.exists(_.text.contains("这次好了"))))
                 _      <- idle(id)
                 d      <- console.flatMap(_.detail(id))
                 _      <- n.set(1)
               yield d
             }
      yield assertTrue(r.status == SessionStatus.Idle)
    }
  ) @@ TestAspect.withLiveClock @@ TestAspect.timeout(60.seconds) @@ TestAspect.sequential
