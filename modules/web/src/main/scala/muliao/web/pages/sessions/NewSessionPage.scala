package muliao.web.pages.sessions

import com.raquo.laminar.api.L.*
import muliao.contract.*
import muliao.web.core.*
import muliao.web.ui.*

import Http.ec

/** 新会话页：选 agent（地址 `?agent=` 或默认 agent）、可选指定模型、写消息、附件、语音，开始后跳到会话页。 */
object NewSessionPage:
  /** 会话用的模型：默认跟 agent 配置走（只显示是哪个），点「指定模型」展开选择器，从 agent 的模型开始改。 */
  private def modelChoice(model: Var[Option[String]], agentModel: Signal[Option[String]]): HtmlElement =
    div(
      child <-- model.signal.map(_.isDefined).distinct.map {
        case false =>
          div(
            cls := "flex items-center gap-2 text-sm text-muted",
            span(child.text <-- agentModel.map(m => s"模型：跟 agent 配置走（${m.fold("未知")(Format.modelLabel)}）")),
            Ui.btn(Variant.Ghost, Size.Sm)(
              "指定模型",
              onClick(_.sample(agentModel)) --> (m => model.set(Some(m.getOrElse(""))))
            )
          )
        case true =>
          div(
            cls := "flex flex-col gap-2",
            muliao.web.pages.agents.ModelInput.view(model.signal.map(_.getOrElse("")), m => model.set(Some(m))),
            div(
              cls := "flex items-center gap-2 text-xs text-muted",
              span("只对这个会话生效，建好后不变"),
              Ui.btn(Variant.Ghost, Size.Sm)("用 agent 的模型", onClick --> (_ => model.set(None)))
            )
          )
      }
    )

  /** @param preset 预选的 agent（地址 `?agent=`，左列正开着它的会话列表）：返回回到那个列表，建好后左列换成实际选用的 agent */
  def view(preset: Option[AgentId]): HtmlElement =
    val agents  = AgentsData.all
    val chosen  = Var(preset)
    val prompt  = Var("")
    // 指定的模型 `<服务商>:<模型名>`；None＝跟 agent 配置走（不展开选择器）
    val model   = Var(Option.empty[String])
    val uploads = new Uploads
    val action  = new Action
    // 新会话还要选 agent：转写结果先填进输入框，由用户点「开始」
    val voice   = new Voice(text => prompt.update(p => Model.appendTranscript(p, text)))
    val list    = AgentsData.list
    val agent   = chosen.signal.combineWith(list).map((c, as) => c.orElse(as.find(_.isDefault).map(_.id)))
    val canStart = agent.combineWith(prompt.signal, uploads.ids, uploads.blocking).map((a, p, ids, b) => a.isDefined && (p.trim.nonEmpty || ids.nonEmpty) && !b)
    val canNow = Var(false)
    val agentNow = Var(Option.empty[AgentId])
    def start(): Unit =
      // 快捷键不经过按钮的禁用状态
      if !action.busy.now() && canNow.now() then
        agentNow.now().foreach { a =>
          action
            .fire(
              Http.call(SessionsApi.create)(NewSession(a, prompt.now().trim, uploads.done.map(_._2.id), model.now())).map(c => Router.update(Route.session(c.id, preset.map(_ => a)))),
              leave = Some(() => ())
            )
        }
    Ui.page("新会话", back = Some(Route.Sessions(preset, None)))(
      canStart --> canNow,
      agent --> agentNow,
      Ui.loading(agents) { data =>
        div(
          cls := "contents",
          child <-- data.map(_.isEmpty).distinct.map {
            case true =>
              div(cls := "flex flex-col items-center gap-3", Ui.emptyHint("还没有 agent。"), Ui.linkButton(Route.agentNew.url)("创建 agent"))
            case false =>
              Ui.card(
                div(
                  cls := "card__content flex flex-col gap-4",
                  AgentPicker[AgentId]("Agent", agent, a => chosen.set(Some(a)), data, _.id),
                  modelChoice(model, agent.combineWith(list).map((a, as) => a.flatMap(id => as.find(_.id == id)).flatMap(_.model))),
                  div(uploads.onPasteFiles, Fields.area("消息", prompt, rowsN = 6, autoFocusOn = true, onSubmit = Some(() => start()))),
                  uploads.pendingView,
                  action.errorView(),
                  Ui.errorAlert(voice.error.signal),
                  div(
                    cls := "flex items-center gap-2",
                    uploads.attachButton(action.busy.signal),
                    voice.button(action.busy.signal),
                    Ui.btn(pending = action.busy.signal, disabledIf = canStart.map(!_))("开始", onClick --> (_ => start()))
                  )
                )
              )
          }
        )
      }
    )
